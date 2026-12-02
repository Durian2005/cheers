//! P2P 身份闸门的端到端验收（T3.3）。
//!
//! 全部用**真实 TLS**：闸门的正确性一半在协议流程，一半在"握手到底有没有要求客户端证书"，
//! 后者用 mock 测不出来——只有真的少发一张证书才能证明。
//!
//! 覆盖协议 §7.2 的四条出口：
//! - 合法对端 → 放行，且放行后能正常收发；
//! - 指纹查不到 / 不是好友 → `identity_unknown`；
//! - 自称与归属不符 → `identity_mismatch`；
//! - 反查不答 → 2 秒后 `identity_timeout`；
//! - 首帧不是 `HELLO` → `hello_required`（校验完成前不放行任何业务帧）。

mod common;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use common::TempDir;
use peerline_client_lib::net::p2p::{
    reason, P2pEvent, P2pListener, PeerResolver, ResolveResult, Role, SelfProfile,
};
use peerline_protocol::frame::read_frame;
use peerline_protocol::identity::Identity;
use peerline_protocol::msg::{Bye, Hello, P2pMsg, Text};
use peerline_protocol::tls::{build_client_config, build_client_config_mtls};
use rustls::pki_types::ServerName;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch, RwLock};
use tokio::time::timeout;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

/// 假的反查器：直接返回预设结果，可加延迟模拟控制通道阻塞。
struct FakeResolver {
    answer: ResolveResult,
    delay: Option<Duration>,
}

impl PeerResolver for FakeResolver {
    fn resolve<'a>(
        &'a self,
        _fingerprint: &'a str,
    ) -> Pin<Box<dyn Future<Output = ResolveResult> + Send + 'a>> {
        let answer = self.answer.clone();
        let delay = self.delay;

        Box::pin(async move {
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }

            answer
        })
    }
}

/// 一台跑着监听器的被动方。
struct Passive {
    port: u16,
    /// 被动方证书指纹：发起方用它做 pinning。
    fingerprint: String,
    /// 被动方身份：构造"另一台机器"时用。
    events: mpsc::UnboundedReceiver<P2pEvent>,
    shutdown: watch::Sender<bool>,
    _dir: TempDir,
}

impl Passive {
    async fn start(answer: ResolveResult, delay: Option<Duration>) -> Self {
        Self::start_with(
            answer,
            delay,
            Some(SelfProfile {
                user_id: "passive_user".to_owned(),
                nickname: "被动方".to_owned(),
            }),
        )
        .await
    }

    /// 起一个"还没登录"的被动方：身份槽位为空，闸门应拒新连接。
    async fn start_unprofiled(answer: ResolveResult) -> Self {
        Self::start_with(answer, None, None).await
    }

    async fn start_with(
        answer: ResolveResult,
        delay: Option<Duration>,
        profile: Option<SelfProfile>,
    ) -> Self {
        let dir = TempDir::new("p2p-gate");
        let identity = Identity::load_or_create(dir.path()).expect("生成本机身份失败");

        let listener = P2pListener::bind(identity, Arc::new(RwLock::new(profile)))
            .await
            .expect("绑定 P2P 端口失败");
        let port = listener.port();
        let fingerprint = listener.fingerprint().to_owned();

        let (events_tx, events) = mpsc::unbounded_channel();
        let (shutdown, shutdown_rx) = watch::channel(false);

        // 监听器自己在后台跑；本结构体只保留观察窗口。
        tokio::spawn(listener.run(
            Arc::new(FakeResolver { answer, delay }),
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

    /// 以"另一台机器"的身份连上来，返回客户端 TLS 流。
    async fn connect(&self, identity: &Identity) -> TlsStream<TcpStream> {
        let config =
            build_client_config_mtls(&self.fingerprint, identity).expect("构建发起方 TLS 配置失败");
        connect_with(config, self.port).await
    }

    /// 等一条事件；超时即断言失败（不用固定 sleep 猜）。
    async fn next_event(&mut self) -> P2pEvent {
        timeout(Duration::from_secs(5), self.events.recv())
            .await
            .expect("等 P2P 事件超时")
            .expect("事件通道已关闭")
    }

    /// 断言短时间内没有任何事件（用于"连握手都没成"的场景）。
    async fn expect_no_event(&mut self) {
        assert!(
            timeout(Duration::from_millis(300), self.events.recv())
                .await
                .is_err(),
            "本不应产生任何 P2P 事件"
        );
    }
}

impl Drop for Passive {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
    }
}

async fn connect_with(config: rustls::ClientConfig, port: u16) -> TlsStream<TcpStream> {
    let tcp = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("连接被动方失败");
    let connector = TlsConnector::from(Arc::new(config));
    let name = ServerName::try_from("peerline").expect("SNI 非法");

    timeout(Duration::from_secs(5), connector.connect(name, tcp))
        .await
        .expect("握手超时")
        .expect("握手失败")
}

fn hello(user_id: &str) -> P2pMsg {
    P2pMsg::Hello(Hello {
        user_id: user_id.to_owned(),
        nickname: "测试".to_owned(),
        avatar: None,
        ts: 1,
        sign: None,
    })
}

async fn send(stream: &mut TlsStream<TcpStream>, msg: &P2pMsg) {
    let body = msg.encode().expect("编码失败");
    peerline_protocol::frame::write_frame(
        stream,
        peerline_protocol::frame::Header::new(msg.ty(), body.len() as u32),
        &body,
    )
    .await
    .expect("写帧失败");
}

/// 读一帧并断言是 `BYE`，返回 reason。
async fn expect_bye(stream: &mut TlsStream<TcpStream>) -> String {
    let (header, body) = timeout(Duration::from_secs(5), read_frame(stream))
        .await
        .expect("等 BYE 超时")
        .expect("读 BYE 失败");

    match P2pMsg::decode(header.ty, &body).expect("解码失败") {
        Some(P2pMsg::Bye(Bye { reason })) => reason,
        other => panic!("期望 BYE，实际收到 {other:?}"),
    }
}

/// 读一帧并断言是 `HELLO`（对端闸门放行前回发的）。
async fn expect_hello(stream: &mut TlsStream<TcpStream>) -> Hello {
    let (header, body) = timeout(Duration::from_secs(5), read_frame(stream))
        .await
        .expect("等对端 HELLO 超时")
        .expect("读对端 HELLO 失败");

    match P2pMsg::decode(header.ty, &body).expect("解码失败") {
        Some(P2pMsg::Hello(hello)) => hello,
        other => panic!("期望 HELLO，实际收到 {other:?}"),
    }
}

#[tokio::test]
async fn 合法对端_反查命中_放行并能收发() {
    let mut passive = Passive::start(Ok(Some("alice".to_owned())), None).await;

    let dir = TempDir::new("p2p-peer");
    let peer_identity = Identity::load_or_create(dir.path()).expect("生成对端身份失败");

    let mut stream = passive.connect(&peer_identity).await;
    send(&mut stream, &hello("alice")).await;

    // 对端先回自己的 HELLO：这既是协议 §7.2 的"双方各发一个"，
    // 也是发起方判断"对端真的放行了"的唯一依据（被拒时收到的是 BYE）。
    let echo = expect_hello(&mut stream).await;
    assert_eq!(echo.user_id, "passive_user");

    // 放行：会话从事件通道交出来，身份取自反查结果而非 HELLO 自称。
    let P2pEvent::Ready(mut session) = passive.next_event().await else {
        panic!("期望 Ready 事件");
    };
    assert_eq!(session.user_id(), "alice");
    assert_eq!(session.role(), Role::Acceptor);

    // 放行之后才允许业务帧：这里发一条 TEXT，应当原样到达对端。
    session
        .send(&P2pMsg::Text(Text {
            msg_id: "m1".to_owned(),
            ts: 1,
            content: "在吗".to_owned(),
            burn: None,
            reveal_sec: None,
        }))
        .await
        .expect("发送 TEXT 失败");

    let (header, body) = timeout(Duration::from_secs(5), read_frame(&mut stream))
        .await
        .expect("等 TEXT 超时")
        .expect("读 TEXT 失败");

    match P2pMsg::decode(header.ty, &body).expect("解码失败") {
        Some(P2pMsg::Text(text)) => assert_eq!(text.content, "在吗"),
        other => panic!("期望 TEXT，实际收到 {other:?}"),
    }
}

#[tokio::test]
async fn 本机未登录_拒新连接() {
    // 监听器在登录前就起了（端口要上报），但身份槽位还空着：
    // 这时无法回发 HELLO，必须拒——放进来只会让对端等到超时。
    // 这条用例只读事件通道以外的状态，不需要 `mut`。
    let passive = Passive::start_unprofiled(Ok(Some("alice".to_owned()))).await;

    let dir = TempDir::new("p2p-noprofile");
    let peer_identity = Identity::load_or_create(dir.path()).expect("生成对端身份失败");

    let mut stream = passive.connect(&peer_identity).await;
    send(&mut stream, &hello("alice")).await;

    assert_eq!(expect_bye(&mut stream).await, reason::LOCAL_NOT_READY);
}

#[tokio::test]
async fn 指纹查不到_identity_unknown() {
    let mut passive = Passive::start(Ok(None), None).await;

    let dir = TempDir::new("p2p-unknown");
    let peer_identity = Identity::load_or_create(dir.path()).expect("生成对端身份失败");

    let mut stream = passive.connect(&peer_identity).await;
    send(&mut stream, &hello("alice")).await;

    assert_eq!(expect_bye(&mut stream).await, reason::IDENTITY_UNKNOWN);

    match passive.next_event().await {
        P2pEvent::Rejected { reason: got, .. } => assert_eq!(got, reason::IDENTITY_UNKNOWN),
        other => panic!("期望 Rejected，实际是 {other:?}"),
    }
}

#[tokio::test]
async fn 自称与归属不符_identity_mismatch() {
    // 指纹归属 alice，但连上来的人自称 bob。
    let mut passive = Passive::start(Ok(Some("alice".to_owned())), None).await;

    let dir = TempDir::new("p2p-mismatch");
    let peer_identity = Identity::load_or_create(dir.path()).expect("生成对端身份失败");

    let mut stream = passive.connect(&peer_identity).await;
    send(&mut stream, &hello("bob")).await;

    assert_eq!(expect_bye(&mut stream).await, reason::IDENTITY_MISMATCH);

    match passive.next_event().await {
        P2pEvent::Rejected { reason: got, .. } => assert_eq!(got, reason::IDENTITY_MISMATCH),
        other => panic!("期望 Rejected，实际是 {other:?}"),
    }
}

#[tokio::test]
async fn 反查超时_identity_timeout() {
    // 控制通道 3 秒才答，超过闸门的 2 秒上限。
    let passive = Passive::start(Ok(Some("alice".to_owned())), Some(Duration::from_secs(3))).await;

    let dir = TempDir::new("p2p-timeout");
    let peer_identity = Identity::load_or_create(dir.path()).expect("生成对端身份失败");

    let mut stream = passive.connect(&peer_identity).await;
    send(&mut stream, &hello("alice")).await;

    let started = std::time::Instant::now();
    assert_eq!(expect_bye(&mut stream).await, reason::IDENTITY_TIMEOUT);

    // 不能"先收下再补校验"：必须在超时点附近断开，而不是等反查慢慢答完。
    assert!(
        started.elapsed() < Duration::from_secs(2) + Duration::from_millis(900),
        "超时判定太晚：{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn 首帧不是hello_直接拒绝且不放行() {
    let mut passive = Passive::start(Ok(Some("alice".to_owned())), None).await;

    let dir = TempDir::new("p2p-notext");
    let peer_identity = Identity::load_or_create(dir.path()).expect("生成对端身份失败");

    let mut stream = passive.connect(&peer_identity).await;

    // 校验完成前就发业务帧：即使反查能命中，也不得放行。
    send(
        &mut stream,
        &P2pMsg::Text(Text {
            msg_id: "m1".to_owned(),
            ts: 1,
            content: "提前发的消息".to_owned(),
            burn: None,
            reveal_sec: None,
        }),
    )
    .await;

    assert_eq!(expect_bye(&mut stream).await, reason::HELLO_REQUIRED);

    match passive.next_event().await {
        P2pEvent::Rejected { reason: got, .. } => assert_eq!(got, reason::HELLO_REQUIRED),
        other => panic!("期望 Rejected，实际是 {other:?}"),
    }
}

#[tokio::test]
async fn 不出示客户端证书_握手即失败() {
    // 这条用例守的是「强制客户端证书」：只"接受"不"要求"时，
    // 对端不交证书也能握手成功，闸门拿不到指纹就退化成"谁都能进"。
    let mut passive = Passive::start(Ok(Some("alice".to_owned())), None).await;

    let config = build_client_config(&passive.fingerprint).expect("构建单向客户端配置失败");
    let tcp = TcpStream::connect(("127.0.0.1", passive.port))
        .await
        .expect("连接被动方失败");
    let connector = TlsConnector::from(Arc::new(config));
    let name = ServerName::try_from("peerline").expect("SNI 非法");

    match timeout(Duration::from_secs(5), connector.connect(name, tcp)).await {
        // 握手被直接拒绝：最直白的结果。
        Ok(Err(_)) => {}

        // TLS 1.3 下客户端可能在收到服务端的 alert 之前就认为握手完成
        // （它发完 Finished 就返回）。这不代表连接可用——读一次必然失败。
        // 判据落在"能不能收发"，而不是"connect 返回了什么"。
        Ok(Ok(mut stream)) => {
            let read = timeout(Duration::from_secs(5), read_frame(&mut stream)).await;
            assert!(
                matches!(read, Ok(Err(_))),
                "缺少客户端证书的连接不该能收发任何帧，实际：{read:?}"
            );
        }

        Err(_) => panic!("握手与首次读都在 5 秒内没有结果"),
    }

    // 闸门根本没跑：不该有 Ready，也不该有 Rejected。
    passive.expect_no_event().await;
}
