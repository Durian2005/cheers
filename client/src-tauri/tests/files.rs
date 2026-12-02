//! 文件传输验收（T4.2–T4.3）：真 TLS + 真 MongoDB 的双向回环。
//!
//! 与 `chat.rs` 同一套基建（两个 hub + 一条真实 P2P 连接），测的是
//! "帧真的到了对面、文件真的落了盘、状态真的落了库"——假 store 只能证明
//! 函数被调用过，证明不了数据在哪里。
//!
//! 覆盖五条链：
//! 1. 正常传输：分块 + SHA-256 校验 + 双方落库 + file_cache 登记；
//! 2. 接收方拒绝：发送方看到 rejected，无文件落地；
//! 3. 发送方取消（OFFER 等待期）：双方都收 canceled，接收方卡片不悬挂；
//! 4. 超限：200 MB 上限在选择时就拒，不产生任何消息；
//! 5. 文件名净化：对端报来的恶意名字落盘时必须还在数据目录里。
//!
//! MongoDB 不可用时跳过（CI 口径），理由与 `chat.rs` 相同。

// 中文用例名不满足 snake_case：测试专用，模块级放行。
#![allow(non_snake_case)]

mod common;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use common::TempDir;
use peerline_client_lib::config;
use peerline_client_lib::net::file::{digest_hex, sha256_of_file, CHUNK_SIZE};
use peerline_client_lib::net::p2p::{
    connect_peer, P2pEvent, P2pListener, PeerEndpointInfo, PeerResolver, ResolveError,
    ResolveResult, SelfProfile,
};
use peerline_client_lib::net::session::{MsgEvent, P2pHub, SendFileError};
use peerline_client_lib::store::LocalStore;
use peerline_protocol::identity::Identity;
use tokio::sync::{mpsc, watch, RwLock};

/// 测试专用的文件落盘根目录。进程级一次性创建（env 是全局的，
/// 不能每个用例各设各的——并行测试会互相覆盖）。
static FILES_DIR: OnceLock<TempDir> = OnceLock::new();

fn ensure_files_dir() -> &'static TempDir {
    FILES_DIR.get_or_init(|| {
        let dir = TempDir::new("files-root");
        // SAFETY：测试进程独占环境变量；set_var 在测试里是唯一现实的选择。
        std::env::set_var("PEERLINE_FILES_DIR", dir.0.to_string_lossy().to_string());
        dir
    })
}

async fn test_store(tag: &str) -> Option<LocalStore> {
    let db = format!("im_client_test_{tag}");
    let store = LocalStore::connect(&config::mongo_uri(), &db).await.ok()?;
    store.drop_database().await.ok()?;
    store.ensure_indexes().await.ok()?;
    Some(store)
}

struct NullResolver(Option<String>);

impl PeerResolver for NullResolver {
    fn resolve<'a>(
        &'a self,
        _fingerprint: &'a str,
    ) -> Pin<Box<dyn Future<Output = ResolveResult> + Send + 'a>> {
        let answer = self.0.clone();
        Box::pin(async move { Ok(answer) })
    }
}

struct FakeDirectory(PeerEndpointInfo);

impl PeerDirectory for FakeDirectory {
    fn endpoint<'a>(
        &'a self,
        _user_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<PeerEndpointInfo>, ResolveError>> + Send + 'a>>
    {
        let answer = Some(self.0.clone());
        Box::pin(async move { Ok(answer) })
    }
}

use peerline_client_lib::net::p2p::PeerDirectory;

/// 一台被动方（回发 HELLO、做闸门），与 chat.rs 同构。
struct Passive {
    port: u16,
    fingerprint: String,
    events: mpsc::UnboundedReceiver<P2pEvent>,
    shutdown: watch::Sender<bool>,
    _dir: TempDir,
}

impl Passive {
    async fn start(user_id: &str, resolve_as: &str) -> Self {
        let dir = TempDir::new("files-passive");
        let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");

        let profile = SelfProfile {
            user_id: user_id.to_owned(),
            nickname: "被动方".to_owned(),
        };

        let listener = P2pListener::bind(identity, Arc::new(RwLock::new(Some(profile))))
            .await
            .expect("绑定失败");
        let port = listener.port();
        let fingerprint = listener.fingerprint().to_owned();

        let (events_tx, events) = mpsc::unbounded_channel();
        let (shutdown, shutdown_rx) = watch::channel(false);

        tokio::spawn(listener.run(
            Arc::new(NullResolver(Some(resolve_as.to_owned()))),
            events_tx,
            shutdown_rx,
        ));

        Self {
            port,
            fingerprint,
            events,
            shutdown,
            _dir: dir,
        }
    }

    fn endpoint(&self) -> PeerEndpointInfo {
        PeerEndpointInfo {
            ip: "127.0.0.1".to_owned(),
            port: self.port,
            fingerprint: self.fingerprint.clone(),
        }
    }

    async fn next_event(&mut self) -> P2pEvent {
        tokio::time::timeout(Duration::from_secs(5), self.events.recv())
            .await
            .expect("等被动方事件超时")
            .expect("事件通道关闭")
    }
}

impl Drop for Passive {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
    }
}

/// 一侧的完整装配。
struct Peer {
    hub: P2pHub,
    store: LocalStore,
    events: mpsc::UnboundedReceiver<MsgEvent>,
    _dir: TempDir,
}

async fn build_peer(tag: &str, user_id: &str) -> Option<Peer> {
    let store = test_store(tag).await?;
    let dir = TempDir::new(&format!("files-{tag}"));

    let owner = Arc::new(RwLock::new(Some(SelfProfile {
        user_id: user_id.to_owned(),
        nickname: user_id.to_owned(),
    })));
    let store_slot = Arc::new(RwLock::new(Some(store.clone())));
    let (tx, events) = mpsc::unbounded_channel();

    Some(Peer {
        hub: P2pHub::new(owner, store_slot, tx),
        store,
        events,
        _dir: dir,
    })
}

/// 把 alice 连到 bob（与 chat.rs 的主链同构）。
async fn link(alice: &Peer, bob: &mut Peer) {
    let mut passive = Passive::start("bob", "alice").await;

    let dir = TempDir::new("files-alice-id");
    let identity = Identity::load_or_create(dir.path()).expect("生成发起方身份失败");
    let local = SelfProfile {
        user_id: "alice".to_owned(),
        nickname: "alice".to_owned(),
    };

    let directory = FakeDirectory(passive.endpoint());
    let session = connect_peer(&directory, &identity, &local, "bob")
        .await
        .expect("建连失败")
        .expect("这条应被保留");

    alice.hub.attach(session).await;

    let P2pEvent::Ready(theirs) = passive.next_event().await else {
        panic!("期望 Ready");
    };
    bob.hub.attach(*theirs).await;

    // passive 在函数结束时被 drop，连接仍由两个 hub 持有。
    std::mem::forget(passive);
}

/// 轮询等条件成立。
async fn wait_until<F, Fut>(mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if check().await {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "等待条件成立超时（10s）"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 从事件流里等到**指定终态**的 FileState（跳过 transferring 等中间态）。
async fn wait_file_state(
    events: &mut mpsc::UnboundedReceiver<MsgEvent>,
    expected: &str,
) -> (u32, String, Option<String>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            tokio::time::Instant::now() < deadline,
            "等到终态 {expected} 超时"
        );

        let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("等文件事件超时")
            .expect("事件通道关闭");

        if let MsgEvent::FileState {
            file_id,
            state,
            reason,
            ..
        } = event
        {
            // 中间态（transferring）跳过；终态不匹配说明真的出错了，照样返回给断言报。
            if state == expected || (state != "transferring" && state != "offered") {
                return (file_id, state, reason);
            }
        }
    }
}

/// 从事件流里等一条 msg:new，返回 (fileId, name, msgId)。
async fn wait_offer(events: &mut mpsc::UnboundedReceiver<MsgEvent>) -> (u32, String, String) {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("等提议事件超时")
            .expect("事件通道关闭");

        if let MsgEvent::New { message, .. } = event {
            if let Some(meta) = &message.file_meta {
                return (meta.file_id, meta.name.clone(), message.msg_id.clone());
            }
        }
    }
}

/// 造一个内容随机的源文件，返回 (路径, 字节数)。
fn make_source(tag: &str, size: usize) -> (std::path::PathBuf, Vec<u8>) {
    let dir = std::env::temp_dir().join(format!("peerline-files-src-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("建临时目录失败");

    // 大小故意跨块边界：2 整块 + 余数，让首尾块都对上。
    let data: Vec<u8> = (0..size).map(|i| ((i * 7 + 13) % 251) as u8).collect();
    let path = dir.join(format!("报告-{tag}.bin"));
    std::fs::write(&path, &data).expect("写源文件失败");
    (path, data)
}

#[tokio::test]
async fn 正常传输_块到齐哈希一致_双方落库() {
    ensure_files_dir();

    let (Some(mut alice), Some(mut bob)) = (
        build_peer("f2f_alice", "alice").await,
        build_peer("f2f_bob", "bob").await,
    ) else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    link(&alice, &mut bob).await;

    let size = CHUNK_SIZE * 2 + 137;
    let (path, data) = make_source("normal", size);

    let start = alice
        .hub
        .send_file("bob", path.to_string_lossy().as_ref())
        .await
        .expect("发起传输失败");
    assert_eq!(start.total, size as u64);

    // B 收到提议 → 接收。
    let (file_id, name, _msg_id) = wait_offer(&mut bob.events).await;
    assert_eq!(file_id, start.file_id);
    bob.hub
        .accept_file("alice", file_id)
        .await
        .expect("同意接收失败");

    // 双方都到终态 done。
    let (a_file, a_state, a_reason) = wait_file_state(&mut alice.events, "done").await;
    assert_eq!(a_file, file_id);
    assert_eq!(a_state, "done", "发送方终态应为 done，原因 {a_reason:?}");

    let (b_file, b_state, b_reason) = wait_file_state(&mut bob.events, "done").await;
    assert_eq!(b_file, file_id);
    assert_eq!(b_state, "done", "接收方终态应为 done，原因 {b_reason:?}");

    // 落盘文件存在且哈希一致。
    let sha = sha256_of_file(&path).await.expect("读源文件失败");
    let sha_hex = digest_hex(&sha);
    let expected_dir = config::files_dir().join(&sha_hex[..16]);
    let final_path = expected_dir.join(&name);
    let written = std::fs::read(&final_path).expect("接收文件应存在");
    assert_eq!(written.len(), size);
    assert_eq!(written, data, "内容逐字节一致");
    assert!(
        !final_path.to_string_lossy().ends_with(".part"),
        "必须已转正"
    );

    // 双方库里都是 done，接收方记录了最终路径。
    let a_history = alice.store.history("alice", "bob", None, 10).await.unwrap();
    assert_eq!(a_history.len(), 1);
    assert_eq!(a_history[0].file_meta.as_ref().unwrap().state, "done");

    let b_history = bob.store.history("bob", "alice", None, 10).await.unwrap();
    assert_eq!(b_history.len(), 1);
    let b_meta = b_history[0].file_meta.as_ref().unwrap();
    assert_eq!(b_meta.state, "done");
    assert_eq!(
        b_meta.local_path.as_deref(),
        Some(final_path.to_string_lossy().as_ref())
    );

    // file_cache 登记了落盘位置（打开文件夹的数据来源）。
    let cached = bob
        .store
        .find_file("bob", file_id)
        .await
        .unwrap()
        .expect("file_cache 应有记录");
    assert_eq!(cached.local_path, final_path.to_string_lossy());
    assert_eq!(cached.direction, "in");
}

#[tokio::test]
async fn 接收方拒绝_发送方收到rejected_无文件落地() {
    ensure_files_dir();

    let (Some(mut alice), Some(mut bob)) = (
        build_peer("rej_alice", "alice").await,
        build_peer("rej_bob", "bob").await,
    ) else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    link(&alice, &mut bob).await;

    let (path, _) = make_source("reject", CHUNK_SIZE + 11);
    let start = alice
        .hub
        .send_file("bob", path.to_string_lossy().as_ref())
        .await
        .expect("发起传输失败");

    let (file_id, _name, _msg_id) = wait_offer(&mut bob.events).await;
    bob.hub
        .reject_file("alice", file_id, "不想收这个文件")
        .await
        .expect("拒绝失败");

    let (_, a_state, _) = wait_file_state(&mut alice.events, "canceled").await;
    assert_eq!(a_state, "rejected", "发送方应看到 rejected");

    // 接收方自己的记录也是 rejected。
    wait_until(|| async {
        bob.store
            .history("bob", "alice", None, 10)
            .await
            .unwrap()
            .first()
            .map(|m| m.file_meta.as_ref().map(|f| f.state.as_str()) == Some("rejected"))
            .unwrap_or(false)
    })
    .await;

    // 这个文件的 sha 目录不存在（并行测试共享 files_dir，只查自己的前缀）。
    let sha_hex = digest_hex(&sha256_of_file(&path).await.expect("读源文件失败"));
    let own_dir = config::files_dir().join(&sha_hex[..16]);
    assert!(
        !own_dir.exists(),
        "拒绝后不应有任何文件落地：{}",
        own_dir.display()
    );

    let _ = start;
}

#[tokio::test]
async fn 发送方在等待期取消_双方一致取消_接收方卡片不悬挂() {
    ensure_files_dir();

    let (Some(mut alice), Some(mut bob)) = (
        build_peer("cxo_alice", "alice").await,
        build_peer("cxo_bob", "bob").await,
    ) else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    link(&alice, &mut bob).await;

    let (path, _) = make_source("cancel", CHUNK_SIZE + 5);
    let start = alice
        .hub
        .send_file("bob", path.to_string_lossy().as_ref())
        .await
        .expect("发起传输失败");

    // B 收到提议但**不表态**；A 直接取消。
    wait_offer(&mut bob.events).await;
    assert!(
        alice.hub.cancel_file("bob", start.file_id).await,
        "应找到在途传输"
    );

    // 双方都是 canceled：发送方看到自己的取消，接收方收到 FILE_ERROR 后也不悬挂。
    let (_, a_state, _) = wait_file_state(&mut alice.events, "canceled").await;
    assert_eq!(a_state, "canceled");

    let (_, b_state, _) = wait_file_state(&mut bob.events, "canceled").await;
    assert_eq!(b_state, "canceled", "接收方应同步收到取消");

    // 双方库里的终态都是 canceled。
    for (store, owner, peer) in [(&alice.store, "alice", "bob"), (&bob.store, "bob", "alice")] {
        wait_until(|| async {
            store
                .history(owner, peer, None, 10)
                .await
                .unwrap()
                .first()
                .map(|m| m.file_meta.as_ref().map(|f| f.state.as_str()) == Some("canceled"))
                .unwrap_or(false)
        })
        .await;
    }
}

#[tokio::test]
async fn 超限文件_选择时就拒_不产生消息() {
    ensure_files_dir();

    let (Some(alice), Some(mut bob)) = (
        build_peer("big_alice", "alice").await,
        build_peer("big_bob", "bob").await,
    ) else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    link(&alice, &mut bob).await;

    // 稀疏文件：set_len 直接把长度撑过上限，不真写 200 MB。
    let dir = std::env::temp_dir().join(format!("peerline-files-big-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("建临时目录失败");
    let path = dir.join("巨大.bin");
    let file = std::fs::File::create(&path).expect("建文件失败");
    file.set_len(200 * 1024 * 1024 + 1).expect("设置长度失败");
    drop(file);

    let result = alice
        .hub
        .send_file("bob", path.to_string_lossy().as_ref())
        .await;

    match result {
        Err(SendFileError::TooLarge { .. }) => {}
        other => panic!("期望 TooLarge，实际 {other:?}"),
    }

    // 没有任何消息产生（ FR-FL7：选择时就拒，不发起传输）。
    let history = alice.store.history("alice", "bob", None, 10).await.unwrap();
    assert!(history.is_empty(), "超限拒绝不应建消息");
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn 接收落盘_文件名被净化_仍在数据目录内() {
    ensure_files_dir();

    let (Some(alice), Some(mut bob)) = (
        build_peer("san_alice", "alice").await,
        build_peer("san_bob", "bob").await,
    ) else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    link(&alice, &mut bob).await;

    // 源文件名本身带穿越意图：发送方净化后按干净名字建 OFFER。
    let dir = std::env::temp_dir().join(format!("peerline-files-san-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("建临时目录失败");
    let path = dir.join("..\\..\\evil.bin");
    std::fs::write(&path, b"payload").expect("写源文件失败");

    let start = alice
        .hub
        .send_file("bob", path.to_string_lossy().as_ref())
        .await
        .expect("带穿越名的文件应被发送方净化后受理");

    let (file_id, name, _) = wait_offer(&mut bob.events).await;
    assert!(!name.contains(".."), "对端收到的名字必须已净化：{name}");
    assert!(!name.contains('\\'), "不应含路径分隔符：{name}");
    assert_eq!(name, "evil.bin");

    bob.hub
        .accept_file("alice", file_id)
        .await
        .expect("接收失败");
    let (_, b_state, b_reason) = wait_file_state(&mut bob.events, "done").await;
    assert_eq!(b_state, "done", "原因 {b_reason:?}");

    // 落盘位置必须在 files_dir 内部，且不含任何 ".." 段。
    let b_meta = bob
        .store
        .history("bob", "alice", None, 10)
        .await
        .unwrap()
        .remove(0)
        .file_meta
        .unwrap();
    let written = b_meta.local_path.unwrap();
    let files_root = config::files_dir().canonicalize().unwrap();
    let written_path = std::path::PathBuf::from(&written).canonicalize().unwrap();
    assert!(
        written_path.starts_with(&files_root),
        "落盘逃出了数据目录：{written}"
    );

    let _ = start;
}
