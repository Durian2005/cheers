//! 发起方建连验收（T3.4）。
//!
//! 全部真实 TLS：发起方的关键风险是"忘了带客户端证书"和"没把端点过期当回事"，
//! 这两件事用 mock 都测不出来——前者只有真的连一个强制 mTLS 的服务端才会暴露，
//! 后者要真的连一个关着的端口。
//!
//! 覆盖：
//! - 正常建连：端点 → 握手 → 双方 `HELLO` → 会话可用；
//! - 对方不在线：`PEER_ENDPOINT.online=false` → `Offline`，不是异常；
//! - 指纹不符：目录里的指纹与对端证书不一致 → `FingerprintMismatch`，不重试；
//! - 端点过期一次：第一次连不上 → 重查端点 → 成功（且只多查一次）；
//! - 对端拒绝：`BYE` 的 reason 原样透出，不吞成"网络错误"。

// 中文用例名不满足 snake_case：测试专用，模块级放行。
#![allow(non_snake_case)]

mod common;

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use common::TempDir;
use peerline_client_lib::net::p2p::{
    connect_peer, reason, ConnectError, P2pListener, PeerDirectory, PeerEndpointInfo, PeerResolver,
    ResolveError, ResolveResult, SelfProfile,
};
use peerline_protocol::identity::Identity;
use tokio::sync::{mpsc, watch, RwLock};

/// 按调用次序返回预设端点；用完后重复最后一个。
///
/// 用"序列"而不是"固定值"，是为了能模拟"目录里还是旧端口，重查才拿到新的"。
struct FakeDirectory {
    answers: StdMutex<Vec<Option<PeerEndpointInfo>>>,
    calls: AtomicUsize,
}

impl FakeDirectory {
    fn new(answers: Vec<Option<PeerEndpointInfo>>) -> Arc<Self> {
        Arc::new(Self {
            answers: StdMutex::new(answers),
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl PeerDirectory for FakeDirectory {
    fn endpoint<'a>(
        &'a self,
        _user_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<PeerEndpointInfo>, ResolveError>> + Send + 'a>>
    {
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        let answer = {
            let list = self.answers.lock().expect("端点序列锁中毒");
            list.get(index)
                .or_else(|| list.last())
                .cloned()
                .unwrap_or(None)
        };

        // 中途发现"没东西可答"是编码错误，不是运行时条件。
        assert!(
            answer.is_some() || !self.answers.lock().expect("锁中毒").is_empty(),
            "FakeDirectory 至少要给一个答案"
        );

        Box::pin(async move { Ok(answer) })
    }
}

/// 假反查器：被动方闸门用它确认发起方身份。
struct FakeResolver {
    answer: ResolveResult,
}

impl PeerResolver for FakeResolver {
    fn resolve<'a>(
        &'a self,
        _fingerprint: &'a str,
    ) -> Pin<Box<dyn Future<Output = ResolveResult> + Send + 'a>> {
        let answer = self.answer.clone();
        Box::pin(async move { answer })
    }
}

/// 一台跑着监听器的被动方。
struct Passive {
    port: u16,
    fingerprint: String,
    events: mpsc::UnboundedReceiver<peerline_client_lib::net::p2p::P2pEvent>,
    shutdown: watch::Sender<bool>,
    _dir: TempDir,
}

impl Passive {
    /// `resolve` 是被动方反查后认定的发起方 userId。
    async fn start(resolve: Option<String>) -> Self {
        let dir = TempDir::new("p2p-connect");
        let identity = Identity::load_or_create(dir.path()).expect("生成本机身份失败");

        let profile = SelfProfile {
            user_id: "passive_user".to_owned(),
            nickname: "被动方".to_owned(),
        };

        let listener = P2pListener::bind(identity, Arc::new(RwLock::new(Some(profile))))
            .await
            .expect("绑定 P2P 端口失败");
        let port = listener.port();
        let fingerprint = listener.fingerprint().to_owned();

        let (events_tx, events) = mpsc::unbounded_channel();
        let (shutdown, shutdown_rx) = watch::channel(false);

        tokio::spawn(listener.run(
            Arc::new(FakeResolver {
                answer: Ok(resolve),
            }),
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

    /// 等被动方那边的事件，用于确认"这次连接真的到了"。
    async fn next_event(&mut self) -> peerline_client_lib::net::p2p::P2pEvent {
        tokio::time::timeout(Duration::from_secs(5), self.events.recv())
            .await
            .expect("等被动方事件超时")
            .expect("事件通道已关闭")
    }
}

impl Drop for Passive {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
    }
}

fn local(user_id: &str) -> SelfProfile {
    SelfProfile {
        user_id: user_id.to_owned(),
        nickname: "发起方".to_owned(),
    }
}

#[tokio::test]
async fn 正常建连_双方HELLO互换后会话可用() {
    // 被动方反查认定发起方是 alice。
    let mut passive = Passive::start(Some("alice".to_owned())).await;

    let dir = TempDir::new("p2p-connect-self");
    let identity = Identity::load_or_create(dir.path()).expect("生成发起方身份失败");

    let directory = FakeDirectory::new(vec![Some(passive.endpoint())]);

    // alice < passive_user：字典序小的发起方该保留这条，所以拿得到会话。
    let session = connect_peer(
        directory.as_ref(),
        &identity,
        &local("alice"),
        "passive_user",
    )
    .await
    .expect("建连不该失败");

    assert_eq!(session.user_id(), "passive_user");
    assert_eq!(session.fingerprint(), passive.fingerprint);
    assert!(session.role().is_initiator());

    // 被动方那边也应当收到一条 Ready，说明两端都认为握完了。
    match passive.next_event().await {
        peerline_client_lib::net::p2p::P2pEvent::Ready(theirs) => {
            assert_eq!(theirs.user_id(), "alice");
            assert!(!theirs.role().is_initiator());
        }
        other => panic!("期望 Ready，实际是 {other:?}"),
    }
}

#[tokio::test]
async fn 本端id较大_对方没发起时也要连得上() {
    // 回归用例：双连去重的旧实现让"id 较大的一方"把自己发起的连接无条件丢掉，
    // 并假设"对方那条正在路上"。可对方根本没发起（它只是被动地在等），
    // 于是两人永远连不上——症状是消息一直"未送达"、对面什么也收不到。
    let mut passive = Passive::start(Some("zoe".to_owned())).await;

    let dir = TempDir::new("p2p-connect-bigger");
    let identity = Identity::load_or_create(dir.path()).expect("生成发起方身份失败");

    let directory = FakeDirectory::new(vec![Some(passive.endpoint())]);

    // "zoe" > "passive_user"：这是旧实现里必然判负的一侧。
    let session = connect_peer(
        directory.as_ref(),
        &identity,
        &local("zoe"),
        "passive_user",
    )
    .await
    .expect("id 较大也要连得上——对方没发起，没有第二条可等");

    assert_eq!(session.user_id(), "passive_user");
    assert!(session.role().is_initiator());

    match passive.next_event().await {
        peerline_client_lib::net::p2p::P2pEvent::Ready(theirs) => {
            assert_eq!(theirs.user_id(), "zoe");
        }
        other => panic!("期望 Ready，实际是 {other:?}"),
    }
}

#[tokio::test]
async fn 对方不在线_返回不在线而不是异常() {
    let dir = TempDir::new("p2p-connect-offline");
    let identity = Identity::load_or_create(dir.path()).expect("生成发起方身份失败");

    let directory = FakeDirectory::new(vec![None]);

    let result = connect_peer(directory.as_ref(), &identity, &local("alice"), "bob").await;

    // 这条路径必须走"明确的业务结论"，不能是 Io 错误——界面上是两句话。
    assert!(matches!(result, Err(ConnectError::Offline)));
}

#[tokio::test]
async fn 指纹不符_报指纹错误且不重查端点() {
    let passive = Passive::start(Some("alice".to_owned())).await;

    let dir = TempDir::new("p2p-connect-fp");
    let identity = Identity::load_or_create(dir.path()).expect("生成发起方身份失败");

    // 目录里给一张错的指纹：pinning 会在握手阶段拒绝。
    let mut endpoint = passive.endpoint();
    endpoint.fingerprint = "00".repeat(32);

    let directory = FakeDirectory::new(vec![Some(endpoint)]);

    let result = connect_peer(
        directory.as_ref(),
        &identity,
        &local("alice"),
        "passive_user",
    )
    .await;

    assert!(matches!(result, Err(ConnectError::FingerprintMismatch)));
    // 指纹不符是安全事件，重试等于反复向中间人证明这里有人在乎。
    assert_eq!(directory.calls(), 1, "指纹不符不该重查端点");
}

#[tokio::test]
async fn 端点过期一次_重查后成功() {
    let passive = Passive::start(Some("alice".to_owned())).await;

    let dir = TempDir::new("p2p-connect-stale");
    let identity = Identity::load_or_create(dir.path()).expect("生成发起方身份失败");

    // 第一次给一个没人监听的端口（连接会被拒绝），第二次才是真端点。
    let stale = PeerEndpointInfo {
        ip: "127.0.0.1".to_owned(),
        // 端口 1 在 Windows/Linux 上都不会有人监听，连接立即被拒。
        port: 1,
        fingerprint: passive.fingerprint.clone(),
    };

    let directory = FakeDirectory::new(vec![Some(stale), Some(passive.endpoint())]);

    let session = connect_peer(
        directory.as_ref(),
        &identity,
        &local("alice"),
        "passive_user",
    )
    .await
    .expect("重查后应当成功");

    assert_eq!(session.user_id(), "passive_user");
    assert_eq!(directory.calls(), 2, "只该重查一次");
}

#[tokio::test]
async fn 对端拒绝_原因原样透出() {
    // 被动方反查查不到 alice（比如还没上报端点）：闸门回 identity_unknown。
    let passive = Passive::start(None).await;

    let dir = TempDir::new("p2p-connect-reject");
    let identity = Identity::load_or_create(dir.path()).expect("生成发起方身份失败");

    let directory = FakeDirectory::new(vec![Some(passive.endpoint())]);

    let result = connect_peer(
        directory.as_ref(),
        &identity,
        &local("alice"),
        "passive_user",
    )
    .await;

    // 被拒是确定性结论：reason 原样带出来，不吞成"网络错误"，也不重试。
    match result {
        Err(ConnectError::Rejected(reason_text)) => {
            assert_eq!(reason_text, reason::IDENTITY_UNKNOWN);
        }
        other => panic!("期望 Rejected(identity_unknown)，实际是 {other:?}"),
    }
}
