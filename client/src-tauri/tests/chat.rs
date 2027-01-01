//! 消息通道验收：文本、ACK、落库、离线补发（T3.5–T3.7）。
//!
//! 全部用**真 TLS + 真 MongoDB**：这几条路径的价值就在"跨进程真的写出去了"，
//! 用假 store 只能证明函数被调用过，证明不了消息真的到了对面、真的落了库。
//!
//! MongoDB 不可用时**跳过**而不是失败：CI 上没有 mongod，把"环境缺依赖"报成
//! "功能坏了"，久了就没人看 CI 了。

// 中文用例名不满足 snake_case：测试专用，模块级放行。
#![allow(non_snake_case)]

mod common;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use common::TempDir;
use peerline_client_lib::config;
use peerline_client_lib::net::p2p::{
    connect_peer, P2pEvent, P2pListener, PeerDirectory, PeerEndpointInfo, PeerResolver,
    ResolveError, ResolveResult, SelfProfile,
};
use peerline_client_lib::net::session::{MsgEvent, P2pHub, SendError, MAX_TEXT_CHARS};
use peerline_client_lib::store::local::{MessageStatus, StoredMessage};
use peerline_client_lib::store::LocalStore;
use peerline_protocol::identity::Identity;
use tokio::sync::{mpsc, watch, RwLock};

/// 连一个测试专用库。MongoDB 不可用返回 `None`，调用方跳过用例。
///
/// 每个用例一个独立库名：并行跑时共用一个库会互相看到对方的消息，
/// 而症状是"偶尔多出一条"，最难查。
async fn test_store(tag: &str) -> Option<LocalStore> {
    let db = format!("im_client_test_{tag}");
    let store = LocalStore::connect(&config::mongo_uri(), &db).await.ok()?;

    // 先清库再建索引：库名固定，不清就会读到上一轮留下的消息，
    // 症状是"断言里的条数多出来几条"，而代码本身没错。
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

/// 一台被动方（会回发 HELLO、做闸门）。
struct Passive {
    port: u16,
    fingerprint: String,
    events: mpsc::UnboundedReceiver<P2pEvent>,
    shutdown: watch::Sender<bool>,
    _dir: TempDir,
}

impl Passive {
    async fn start(user_id: &str, resolve_as: &str) -> Self {
        let dir = TempDir::new("chat-passive");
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

/// 一侧的完整装配：store + hub + 事件接收端。
struct Peer {
    hub: P2pHub,
    store: LocalStore,
    events: mpsc::UnboundedReceiver<MsgEvent>,
    _dir: TempDir,
}

async fn build_peer(tag: &str, user_id: &str) -> Option<Peer> {
    let store = test_store(tag).await?;
    let dir = TempDir::new(&format!("chat-{tag}"));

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

/// 轮询等待条件成立；超时即断言失败（不用固定 sleep 猜时间）。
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

/// 等一条 `msg:new` 事件。
async fn wait_new(events: &mut mpsc::UnboundedReceiver<MsgEvent>) -> (String, String) {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("等消息事件超时")
            .expect("事件通道关闭");

        if let MsgEvent::New { peer_id, message } = event {
            return (peer_id, message.content);
        }
    }
}

/// 等一条 `MsgEvent::Typing`，跳过其它事件。
async fn wait_typing(events: &mut mpsc::UnboundedReceiver<MsgEvent>) -> (String, bool) {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("等输入状态事件超时")
            .expect("事件通道关闭");

        if let MsgEvent::Typing { peer_id, is_typing } = event {
            return (peer_id, is_typing);
        }
    }
}

#[tokio::test]
async fn 双端收发_文本送达且各自落库() {
    let (Some(alice), Some(bob)) = (
        build_peer("a2b_alice", "alice").await,
        build_peer("a2b_bob", "bob").await,
    ) else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    let mut passive = Passive::start("bob", "alice").await;

    let dir = TempDir::new("chat-alice-id");
    let identity = Identity::load_or_create(dir.path()).expect("生成发起方身份失败");
    let local = SelfProfile {
        user_id: "alice".to_owned(),
        nickname: "alice".to_owned(),
    };

    let directory = FakeDirectory(passive.endpoint());
    let session = connect_peer(&directory, &identity, &local, "bob")
        .await
        .expect("建连失败");

    alice.hub.attach(session).await;

    // 被动方那边也接进自己的 hub：收消息、回 ACK 都由它做。
    let P2pEvent::Ready(theirs) = passive.next_event().await else {
        panic!("期望 Ready");
    };
    let mut bob = bob;
    bob.hub.attach(*theirs).await;

    let outcome = alice
        .hub
        .send_text("bob", "你好，第一条消息", None, false)
        .await
        .expect("发送失败");

    match outcome {
        peerline_client_lib::net::session::SendOutcome::Delivered { msg_id } => {
            // 发送方库里是 delivered。
            let history = alice.store.history("alice", "bob", None, 10).await.unwrap();
            assert_eq!(history.len(), 1);
            assert_eq!(history[0].msg_id, msg_id);
            assert_eq!(history[0].status, "delivered");
            assert_eq!(history[0].direction, "out");
        }
        other => panic!("期望 Delivered，实际 {other:?}"),
    }

    // 接收方：上屏事件 + 自己库里一条 in/delivered。
    let (from, content) = wait_new(&mut bob.events).await;
    assert_eq!(from, "alice");
    assert_eq!(content, "你好，第一条消息");

    let bob_history = bob.store.history("bob", "alice", None, 10).await.unwrap();
    assert_eq!(bob_history.len(), 1);
    assert_eq!(bob_history[0].direction, "in");
    assert_eq!(bob_history[0].status, MessageStatus::Delivered.as_str());
}

#[tokio::test]
async fn 重复消息只落一条_第二次返回false() {
    let Some(store) = test_store("dedupe").await else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    let message = peerline_client_lib::store::local::StoredMessage {
        msg_id: "11111111-2222-4333-8444-555555555555".to_owned(),
        conv_id: "bob".to_owned(),
        direction: "in".to_owned(),
        content: "重传".to_owned(),
        ts: 1,
        status: "delivered".to_owned(),
        msg_type: "text".to_owned(),
        file_meta: None,
        burn_meta: None,
    };

    assert!(
        store.insert_message("alice", &message).await.unwrap(),
        "第一次应插入成功"
    );

    // 第二次撞唯一索引：返回 false，**不是错误**（网络抖动重传是常态）。
    assert!(
        !store.insert_message("alice", &message).await.unwrap(),
        "重复消息应被识别为已存在"
    );

    let items = store.history("alice", "bob", None, 10).await.unwrap();
    assert_eq!(items.len(), 1, "库里必须只有一条");
}

#[tokio::test]
async fn 对方离线_入队且上线后按序补发() {
    let (Some(alice), Some(mut bob)) = (
        build_peer("queue_alice", "alice").await,
        build_peer("queue_bob", "bob").await,
    ) else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    // 1. 还没有连接：三条消息全部入队。
    for text in ["第一条", "第二条", "第三条"] {
        let outcome = alice
            .hub
            .send_text("bob", text, None, false)
            .await
            .expect("入队失败");
        assert!(
            matches!(
                outcome,
                peerline_client_lib::net::session::SendOutcome::Queued { .. }
            ),
            "离线时应入队，实际 {outcome:?}"
        );
    }

    let queued = alice.store.queued_for("alice", "bob", 10).await.unwrap();
    assert_eq!(queued.len(), 3);
    assert_eq!(queued[0].content, "第一条", "队列必须按时间升序");

    // 2. 建连：attach 会自动触发补发。
    let mut passive = Passive::start("bob", "alice").await;
    let dir = TempDir::new("queue-alice-id");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let local = SelfProfile {
        user_id: "alice".to_owned(),
        nickname: "alice".to_owned(),
    };

    let directory = FakeDirectory(passive.endpoint());
    let session = connect_peer(&directory, &identity, &local, "bob")
        .await
        .expect("建连失败");

    // 先让接收方接管连接，再让发送方 attach：attach 会立刻开始补发，
    // 如果此时对端还没在读，第一条就等不到 ACK，补发会停在那里（真实场景里
    // 对端的 Ready 处理是即时的，这里要显式复现那个顺序）。
    let P2pEvent::Ready(theirs) = passive.next_event().await else {
        panic!("期望 Ready");
    };
    bob.hub.attach(*theirs).await;

    alice.hub.attach(session).await;

    // 3. 对方按序收到三条。
    let mut received = Vec::new();
    for _ in 0..3 {
        let (_, content) = wait_new(&mut bob.events).await;
        received.push(content);
    }
    assert_eq!(received, vec!["第一条", "第二条", "第三条"]);

    // 4. 发送方队列清空、状态变 delivered。
    // 补发是后台任务，attach 返回时不一定跑完——轮询等到状态收敛，而不是睡固定时长。
    // 队列空 ≠ 全部送达：最后一条可能在"已出队、等 ACK"的 `sending` 状态。
    // 所以等到"队列空且每条都是 delivered"，而不是只等队列空。
    wait_until(|| async {
        let queued = alice
            .store
            .queued_for("alice", "bob", 10)
            .await
            .unwrap_or_default();
        if !queued.is_empty() {
            return false;
        }

        let history = alice
            .store
            .history("alice", "bob", None, 10)
            .await
            .unwrap_or_default();

        history.len() == 3 && history.iter().all(|m| m.status == "delivered")
    })
    .await;
}

#[tokio::test]
async fn 超长消息被拒且不落库() {
    let (Some(alice), _bob) = (
        build_peer("long_alice", "alice").await,
        build_peer("long_bob", "bob").await,
    ) else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    let too_long = "字".repeat(MAX_TEXT_CHARS + 1);

    match alice.hub.send_text("bob", &too_long, None, false).await {
        Err(SendError::TooLong { len, max }) => {
            assert_eq!(len, MAX_TEXT_CHARS + 1);
            assert_eq!(max, MAX_TEXT_CHARS);
        }
        other => panic!("期望 TooLong，实际 {other:?}"),
    }

    // 拒绝必须在落库之前：否则会在历史里留下一条永远发不出去的"消息"。
    let items = alice.store.history("alice", "bob", None, 10).await.unwrap();
    assert!(items.is_empty(), "超长消息不该落库");

    // 恰好 4000 字应当通过校验（只是没连接，所以入队）。
    let exact = "字".repeat(MAX_TEXT_CHARS);
    assert!(alice
        .hub
        .send_text("bob", &exact, None, false)
        .await
        .is_ok());
}

#[tokio::test]
async fn 换账号看不到上一个账号的消息() {
    let Some(store) = test_store("isolation").await else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    let message = peerline_client_lib::store::local::StoredMessage {
        msg_id: "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".to_owned(),
        conv_id: "bob".to_owned(),
        direction: "in".to_owned(),
        content: "只给 alice 看".to_owned(),
        ts: 1,
        status: "delivered".to_owned(),
        msg_type: "text".to_owned(),
        file_meta: None,
        burn_meta: None,
    };

    store.insert_message("alice", &message).await.unwrap();

    // 换账号：同样的会话 id，但 owner 不同 -> 查不到。
    let items = store.history("carol", "bob", None, 10).await.unwrap();
    assert!(items.is_empty(), "换账号必须看不到别人的消息");
}

/// `TYPING(23)` 只转事件、不落库（protocol §4.4）。
///
/// 两条断言各自对应一条容易写错的地方：
/// 1. 帧真的到了对端并变成事件（接线通了）；
/// 2. 收件箱里**一条消息都没有**——输入提示一旦被当成消息落库，
///    "正在输入"就会变成历史记录里的一条垃圾，而且会进未读计数。
#[tokio::test]
async fn 输入提示_到达对端但不落库() {
    let (Some(alice), Some(mut bob)) = (
        build_peer("a2t_alice", "alice").await,
        build_peer("a2t_bob", "bob").await,
    ) else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    let mut passive = Passive::start("bob", "alice").await;

    let dir = TempDir::new("chat-alice-typing");
    let identity = Identity::load_or_create(dir.path()).expect("生成发起方身份失败");
    let local = SelfProfile {
        user_id: "alice".to_owned(),
        nickname: "alice".to_owned(),
    };

    let directory = FakeDirectory(passive.endpoint());
    let session = connect_peer(&directory, &identity, &local, "bob")
        .await
        .expect("建连失败");

    alice.hub.attach(session).await;

    let P2pEvent::Ready(theirs) = passive.next_event().await else {
        panic!("期望 Ready");
    };
    bob.hub.attach(*theirs).await;

    assert!(alice.hub.set_typing("bob", true).await, "输入提示应发出");
    let (from, is_typing) = wait_typing(&mut bob.events).await;
    assert_eq!(from, "alice");
    assert!(is_typing);

    assert!(alice.hub.set_typing("bob", false).await);
    let (_, stopped) = wait_typing(&mut bob.events).await;
    assert!(!stopped, "停止输入应原样透传 false");

    let bob_history = bob.store.history("bob", "alice", None, 10).await.unwrap();
    assert!(
        bob_history.is_empty(),
        "输入提示不能落库，实际 {} 条",
        bob_history.len()
    );

    // 对端不在线：不发也不报错（提示性帧允许直接丢）。
    assert!(!alice.hub.set_typing("nobody", true).await);
}

/// `READ(24)`：对方回执后，发送方的气泡从 `delivered` 升级为 `read`（protocol §4.5）。
#[tokio::test]
async fn 已读回执_把已送达的消息升级为已读() {
    let (Some(mut alice), Some(mut bob)) = (
        build_peer("a2r_alice", "alice").await,
        build_peer("a2r_bob", "bob").await,
    ) else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    let mut passive = Passive::start("bob", "alice").await;

    let dir = TempDir::new("chat-alice-read");
    let identity = Identity::load_or_create(dir.path()).expect("生成发起方身份失败");
    let local = SelfProfile {
        user_id: "alice".to_owned(),
        nickname: "alice".to_owned(),
    };

    let directory = FakeDirectory(passive.endpoint());
    let session = connect_peer(&directory, &identity, &local, "bob")
        .await
        .expect("建连失败");

    alice.hub.attach(session).await;

    let P2pEvent::Ready(theirs) = passive.next_event().await else {
        panic!("期望 Ready");
    };
    bob.hub.attach(*theirs).await;

    let outcome = alice
        .hub
        .send_text("bob", "读我", None, false)
        .await
        .expect("发送失败");
    let msg_id = match outcome {
        peerline_client_lib::net::session::SendOutcome::Delivered { msg_id } => msg_id,
        other => panic!("期望 Delivered，实际 {other:?}"),
    };
    let (_, content) = wait_new(&mut bob.events).await;
    assert_eq!(content, "读我");

    assert!(bob.hub.send_read("alice", &msg_id).await, "已读回执应发出");

    wait_until(|| async {
        let history = alice
            .store
            .history("alice", "bob", None, 10)
            .await
            .unwrap_or_default();
        history.len() == 1 && history[0].status == MessageStatus::Read.as_str()
    })
    .await;

    // 界面靠 `msg:status` 实时更新，不能等重开会话才从库里读出来。
    let mut saw_read_event = false;
    for _ in 0..10 {
        let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_secs(2), alice.events.recv()).await
        else {
            break;
        };
        if let MsgEvent::Status {
            msg_id: id, status, ..
        } = event
        {
            if id == msg_id && status == MessageStatus::Read {
                saw_read_event = true;
                break;
            }
        }
    }
    assert!(saw_read_event, "应推送 `read` 状态事件");

    // 对方不在线：回执发不出去也不报错（可丢提示帧，不排队）。
    assert!(!bob.hub.send_read("nobody", &msg_id).await);
}

/// 造一条本端外发消息，给「已读到哪条为止」的边界用例用。
fn out_message(msg_id: &str, ts: i64, status: &str, burn: bool) -> StoredMessage {
    StoredMessage {
        msg_id: msg_id.to_owned(),
        conv_id: "bob".to_owned(),
        direction: "out".to_owned(),
        content: if burn {
            String::new()
        } else {
            msg_id.to_owned()
        },
        ts,
        status: status.to_owned(),
        msg_type: "text".to_owned(),
        file_meta: None,
        burn_meta: burn.then_some(peerline_client_lib::store::local::BurnMeta {
            burned_at: None,
            reveal_sec: None,
            enc: None,
        }),
    }
}

/// `mark_read_up_to` 的边界：只升级目标及更早的 `delivered`，只升不降，幂等。
#[tokio::test]
async fn 已读回执_只升级到目标为止且不动失败与闪照() {
    let Some(store) = test_store("readup").await else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    let owner = "alice";
    let base = 1_700_000_000_000_i64;
    for item in [
        out_message("m1", base + 1000, "delivered", false),
        out_message("m2", base + 2000, "failed", false),
        out_message("m3", base + 3000, "delivered", true), // 闪照
        out_message("m4", base + 4000, "delivered", false),
        out_message("m5", base + 5000, "delivered", false),
    ] {
        assert!(store.insert_message(owner, &item).await.unwrap());
    }

    // 回执到 m4 为止：m1、m4 升级为 read；m2 failed / m3 闪照 / m5 更晚都不动。
    let changed = store.mark_read_up_to(owner, "bob", "m4").await.unwrap();
    assert_eq!(changed.len(), 2, "实际改动 {changed:?}");
    assert!(changed.contains(&"m1".to_owned()) && changed.contains(&"m4".to_owned()));

    let history = store.history(owner, "bob", None, 10).await.unwrap();
    let status_of = |id: &str| {
        history
            .iter()
            .find(|m| m.msg_id == id)
            .map(|m| m.status.clone())
            .unwrap()
    };
    assert_eq!(status_of("m1"), "read");
    assert_eq!(status_of("m2"), "failed");
    assert_eq!(status_of("m3"), "delivered");
    assert_eq!(status_of("m4"), "read");
    assert_eq!(status_of("m5"), "delivered");

    // 重复回执幂等；未知 msgId 静默忽略；更早的回执不能把已读降回去。
    assert!(store
        .mark_read_up_to(owner, "bob", "m4")
        .await
        .unwrap()
        .is_empty());
    assert!(store
        .mark_read_up_to(owner, "bob", "不存在")
        .await
        .unwrap()
        .is_empty());
    assert!(store
        .mark_read_up_to(owner, "bob", "m1")
        .await
        .unwrap()
        .is_empty());
    let history = store.history(owner, "bob", None, 10).await.unwrap();
    let m4 = history.iter().find(|m| m.msg_id == "m4").unwrap();
    assert_eq!(m4.status, "read");
}

#[tokio::test]
async fn requeue_stuck_只回退普通外发文本_闪照与文件绝不进队列() {
    let Some(store) = test_store("requeue_scope").await else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };
    let owner = "alice";
    let ts = 1_700_000_100_000_i64;

    let normal = out_message("stuck-normal", ts, "sending", false);
    let burn = StoredMessage {
        burn_meta: Some(peerline_client_lib::store::local::BurnMeta {
            burned_at: None,
            reveal_sec: Some(10),
            enc: None,
        }),
        ..out_message("stuck-burn", ts + 1, "sending", true)
    };
    let file = StoredMessage {
        msg_type: "file".to_owned(),
        ..out_message("stuck-file", ts + 2, "sending", false)
    };
    for item in [&normal, &burn, &file] {
        assert!(store.insert_message(owner, item).await.unwrap());
    }

    let changed = store.requeue_stuck(owner).await.unwrap();
    assert_eq!(
        changed, 1,
        "只应把普通外发文本退回队列，实际改了 {changed} 条"
    );

    let history = store.history(owner, "bob", None, 10).await.unwrap();
    let status_of = |id: &str| {
        history
            .iter()
            .find(|m| m.msg_id == id)
            .map(|m| m.status.as_str())
            .unwrap()
    };
    assert_eq!(status_of("stuck-normal"), "queued");
    assert_eq!(status_of("stuck-burn"), "sending", "闪照绝不进离线队列");
    assert_eq!(status_of("stuck-file"), "sending", "文件不塞进文本队列");
}
