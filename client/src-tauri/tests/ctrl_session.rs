//!
//! 中文用例名不满足 snake_case：测试专用，模块级放行。
#![allow(non_snake_case)]

//! 常驻会话的端到端测试：真 TLS 服务端 + 真登录往返 + 真断线重连。
//!
//! 服务端用一个「闸门」模拟杀进程与重启：闸门放下时，已有连接立即被掐断、
//! 新连接只 accept TCP 就丢弃——客户端看到的是 TLS 握手中途断流，与真实
//! "服务端挂了"的网络表现一致；闸门抬起来就是服务端恢复。
//! 不重绑端口：监听器全程存活，避免了"杀掉再重bind同端口"的 Windows 竞态。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use peerline_client_lib::net::ctrl_session::{
    ConnState, Credentials, CtrlResolver, CtrlSession, EndpointInfo, Expect, SessionEvent,
};
use peerline_client_lib::net::p2p::{PeerResolver, ResolveError};
use peerline_client_lib::trust::{TrustDecision, TrustStore};
use peerline_protocol::frame::{read_frame, write_frame, Header};
use peerline_protocol::identity::Identity;
use peerline_protocol::msg::{
    ControlMsg, Empty, FriendProfile, FriendReq, FriendSearch, FriendSearchResult, LoginErr,
    LoginOk, PeerIdentify, PeerIdentifyReq, Presence, Relation, SearchItem,
};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio_rustls::TlsAcceptor;

mod common;
use common::{server_config, TempDir};

/// 消息类型号（协议 §3，与 fixtures 同源）。测试里不出现裸数字。
const TY_LOGIN: u8 = 1;
const TY_LOGIN_OK: u8 = 2;
const TY_LOGIN_ERR: u8 = 3;
const TY_ENDPOINT: u8 = 6;
const TY_PING: u8 = 18;
const TY_PONG: u8 = 19;
const TY_FRIEND_SEARCH: u8 = 9;
const TY_PEER_IDENTIFY_REQ: u8 = 50;

/// 服务端视角的事件记录，测试据此断言"服务端到底看到了什么"。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    /// 一次 TCP accept（含被闸门丢弃的）。
    Conn,
    /// 收到 LOGIN 帧。
    Login,
    /// 收到 PING 帧。
    Ping,
    /// 收到 ENDPOINT 帧：登录后上报的 P2P 监听端口与证书指纹。
    Endpoint { port: u16, fingerprint: String },
}

#[derive(Clone)]
struct ServerOptions {
    /// 闸门：true=正常服务；false=掐断已有连接、丢弃新连接。
    /// watch::Receiver 本身可克隆，每条连接拿一个独立克隆监听闸门变化。
    up: watch::Receiver<bool>,
    /// 收到 PING 是否回 PONG；false 时不回、不断开——模拟"对端黑洞"，
    /// 用于驱动「两次无 PONG 判掉线」路径。
    respond_pings: Arc<AtomicBool>,
    /// 收到 LOGIN 是否拒绝（回 1001）。
    reject_login: Arc<AtomicBool>,
    /// 收到 LOGIN 是否回 1008（服务存储暂不可用）：模拟 MongoDB 抖动后恢复。
    storage_down_login: Arc<AtomicBool>,
    seen: Arc<StdMutex<Vec<Seen>>>,
    /// 脚本化应答：收到某 type 的请求帧时，回预置的这条消息（用它自己的 type 写出）。
    scripted: Arc<StdMutex<HashMap<u8, ControlMsg>>>,
    /// 登录成功后要主动推送的帧（每次登录都发，模拟服务端推送）。
    pushes: Arc<StdMutex<Vec<ControlMsg>>>,
}

impl ServerOptions {
    fn new() -> (Self, watch::Sender<bool>) {
        let (up_tx, up_rx) = watch::channel(true);
        let opts = Self {
            up: up_rx,
            respond_pings: Arc::new(AtomicBool::new(true)),
            reject_login: Arc::new(AtomicBool::new(false)),
            storage_down_login: Arc::new(AtomicBool::new(false)),
            seen: Arc::new(StdMutex::new(Vec::new())),
            scripted: Arc::new(StdMutex::new(HashMap::new())),
            pushes: Arc::new(StdMutex::new(Vec::new())),
        };
        (opts, up_tx)
    }

    /// 预置脚本：收到 `request_ty` 的帧时回 `reply`（按 reply 自己的 type 写出）。
    fn script(&self, request_ty: u8, reply: ControlMsg) {
        self.scripted
            .lock()
            .expect("脚本锁中毒")
            .insert(request_ty, reply);
    }

    /// 排一条登录成功后要推的帧。
    fn queue_push(&self, msg: ControlMsg) {
        self.pushes.lock().expect("推送队列锁中毒").push(msg);
    }

    fn scripted_reply(&self, request_ty: u8) -> Option<ControlMsg> {
        self.scripted
            .lock()
            .expect("脚本锁中毒")
            .get(&request_ty)
            .cloned()
    }

    fn take_pushes(&self) -> Vec<ControlMsg> {
        std::mem::take(&mut self.pushes.lock().expect("推送队列锁中毒"))
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("seen 锁中毒").clone()
    }

    fn seen_count(&self, kind: &Seen) -> usize {
        self.seen().into_iter().filter(|s| s == kind).count()
    }

    fn push_seen(&self, item: Seen) {
        self.seen.lock().expect("seen 锁中毒").push(item);
    }
}

/// 起测试服务端，返回监听地址。任务随闸门发送端被丢弃而退出（测试进程内无所谓）。
async fn spawn_server(identity: &Identity, opts: ServerOptions) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定回环端口失败");
    let addr = listener.local_addr().expect("读取本地地址失败").to_string();
    let acceptor = TlsAcceptor::from(server_config(identity));

    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener
                .accept()
                .await
                .expect("accept 失败（闸门任务被中止）");

            opts.push_seen(Seen::Conn);

            // 闸门放下：新连接只收 TCP 就丢弃——客户端表现为握手断流。
            if !*opts.up.borrow() {
                drop(tcp);
                continue;
            }

            let mut stream = match acceptor.accept(tcp).await {
                Ok(stream) => stream,
                Err(_) => continue, // 客户端拒绝证书（指纹不符测试路径）
            };

            // 每条连接独立服务，直到对端关闭或闸门放下（放下即掐断=模拟服务端死亡）。
            // watch 克隆继承源接收端的 seen 版本：闸门 false→true 一个周期后，
            // 新连接的 changed() 会被积压变更立即误触发、秒断连接（CI 上表现为
            // 重连后收到 EOF）。先同步到当前值，changed() 只等下一次变化。
            let mut up_changed = opts.up.clone();
            up_changed.borrow_and_update();
            loop {
                let frame = tokio::select! {
                    _ = up_changed.changed() => break, // 服务端"死了"：断开所有已有连接
                    r = read_frame(&mut stream) => match r {
                        Ok(frame) => frame,
                        Err(_) => break,
                    },
                };
                let (header, body) = frame;

                match header.ty {
                    TY_LOGIN => {
                        opts.push_seen(Seen::Login);
                        let (reply, ty) = if opts.storage_down_login.load(Ordering::SeqCst) {
                            (
                                ControlMsg::LoginErr(LoginErr {
                                    code: 1008,
                                    message: "服务存储暂不可用，请稍后重试".to_owned(),
                                }),
                                TY_LOGIN_ERR,
                            )
                        } else if opts.reject_login.load(Ordering::SeqCst) {
                            (
                                ControlMsg::LoginErr(LoginErr {
                                    code: 1001,
                                    message: "用户名或密码错误".to_owned(),
                                }),
                                TY_LOGIN_ERR,
                            )
                        } else {
                            (
                                ControlMsg::LoginOk(LoginOk {
                                    user_id: "u_test_1".to_owned(),
                                    username: Some("202600001".to_owned()),
                                    // token 格式随意：M1 服务端只签发不校验，测试也不校验。
                                    token: "t".repeat(64),
                                    nickname: "测试甲".to_owned(),
                                    avatar: None,
                                    signature: None,
                                }),
                                TY_LOGIN_OK,
                            )
                        };
                        let payload = reply.encode().expect("应答编码失败");
                        write_frame(&mut stream, Header::new(ty, payload.len() as u32), &payload)
                            .await
                            .expect("应答写出失败");

                        // 排队的推送只在登录成功后发：插队在 LoginOk 之前会被
                        // 客户端的登录等待循环当作「其他帧」丢弃。
                        if ty == TY_LOGIN_OK {
                            for push in opts.take_pushes() {
                                let payload = push.encode().expect("推送编码失败");
                                write_frame(
                                    &mut stream,
                                    Header::new(push.ty(), payload.len() as u32),
                                    &payload,
                                )
                                .await
                                .expect("推送写出失败");
                            }
                        }
                    }
                    TY_PING => {
                        opts.push_seen(Seen::Ping);
                        // 黑洞模式：收到 PING 不回也不断开，让客户端的
                        // 「两次无 PONG 判掉线」计时器自己走完。
                        if opts.respond_pings.load(Ordering::SeqCst) {
                            let pong = ControlMsg::Pong(Empty {});
                            let payload = pong.encode().expect("PONG 编码失败");
                            write_frame(
                                &mut stream,
                                Header::new(TY_PONG, payload.len() as u32),
                                &payload,
                            )
                            .await
                            .expect("PONG 写出失败");
                        }
                    }

                    // 端点上报没有应答帧：只记录服务端收到了什么，供测试断言。
                    TY_ENDPOINT => {
                        if let Ok(Some(ControlMsg::Endpoint(endpoint))) =
                            ControlMsg::decode(header.ty, &body)
                        {
                            opts.push_seen(Seen::Endpoint {
                                port: endpoint.listen_port,
                                fingerprint: endpoint.cert_fingerprint,
                            });
                        }
                    }

                    // 脚本化应答：应答按它自己的 type 写出（请求 9 → 应答 10 这类错位是常态）。
                    ty if opts.scripted_reply(ty).is_some() => {
                        let reply = opts.scripted_reply(ty).expect("刚在守卫里确认过有脚本");
                        let payload = reply.encode().expect("脚本应答编码失败");
                        write_frame(
                            &mut stream,
                            Header::new(reply.ty(), payload.len() as u32),
                            &payload,
                        )
                        .await
                        .expect("脚本应答写出失败");
                    }

                    _ => {} // 未知帧忽略，保持连接（协议 §2.3 向前兼容）
                }
            }
        }
    });

    addr
}

/// 事件收集器：转发任务把会话事件全部落进共享缓冲，等待时从历史里找。
///
/// 直接在 channel 上 `recv` 会漏掉「等待调用之前已经到达」的事件——重试恰好
/// 落在闸门窗口内时，`Connected`/`LoginOk` 可能先于断言发出。CI 慢机器上
/// 这个窗口放大成真实 flake（run #6 红的根因），本地快反而测不出来。
type Collector = Arc<StdMutex<Vec<SessionEvent>>>;

fn collect(mut events: mpsc::UnboundedReceiver<SessionEvent>) -> Collector {
    let buf: Collector = Arc::new(StdMutex::new(Vec::new()));
    let sink = Arc::clone(&buf);
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            sink.lock().expect("事件缓冲锁中毒").push(event);
        }
    });
    buf
}

/// 从收集器的历史里按谓词找事件，找不到就轮询等新事件，超时 panic。
/// 命中的事件从缓冲移除（同一事件不会被两次断言命中）。
async fn wait_event(
    collected: &Collector,
    pred: impl Fn(&SessionEvent) -> bool,
    what: &str,
    secs: u64,
) -> SessionEvent {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    let pred = &pred;
    loop {
        {
            let mut buf = collected.lock().expect("事件缓冲锁中毒");
            if let Some(i) = buf.iter().position(pred) {
                return buf.swap_remove(i);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            let buf = collected.lock().expect("事件缓冲锁中毒");
            panic!("等待 {what} 超时（{secs}s），已收到的事件：{buf:?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn test_credentials(username: &str) -> Credentials {
    Credentials {
        username: username.to_owned(),
        // 格式合法的占位派生串：测试服务端不做哈希校验，只走流程。
        password_hash:
            "pbkdf2$10000$X52Ck5RqWH+wMQYIrx/sxw==$BOvyliuAauNfFyRZfx7VPEnQoNjkLC0S0XZixm/Zwp8="
                .to_owned(),
    }
}

#[tokio::test]
async fn 登录后杀服务端_重启后自动重连并重新登录() {
    let dir = TempDir::new("session-reconnect");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (opts, gate) = ServerOptions::new();
    let addr = spawn_server(&identity, opts.clone()).await;
    let trust_path = dir.path().join("known_hosts.json");

    let (session, events) = CtrlSession::spawn(addr, trust_path, test_credentials("alice"));
    let events = collect(events);

    // 1. 首次连接并登录成功（会话先广播 Connected，再广播 LoginOk）。
    wait_event(
        &events,
        |e| matches!(e, SessionEvent::State(ConnState::Connected)),
        "Connected",
        10,
    )
    .await;
    let first = wait_event(
        &events,
        |e| matches!(e, SessionEvent::LoginOk { .. }),
        "首次 LoginOk",
        10,
    )
    .await;
    let SessionEvent::LoginOk {
        user_id, nickname, ..
    } = first
    else {
        unreachable!()
    };
    assert_eq!(user_id, "u_test_1");
    assert_eq!(nickname, "测试甲");

    // 2. 杀服务端：闸门放下 → 已有连接被掐断 → 客户端进入重连。
    gate.send(false).expect("闸门已关");
    wait_event(
        &events,
        |e| matches!(e, SessionEvent::State(ConnState::Reconnecting)),
        "Reconnecting",
        10,
    )
    .await;

    // 3. 重启服务端：闸门抬起。客户端固定 3s 重试，应在 10s 内恢复并重新登录。
    gate.send(true).expect("闸门已关");
    wait_event(
        &events,
        |e| matches!(e, SessionEvent::State(ConnState::Connected)),
        "恢复 Connected",
        10,
    )
    .await;
    wait_event(
        &events,
        |e| matches!(e, SessionEvent::LoginOk { .. }),
        "重连后的 LoginOk",
        10,
    )
    .await;

    // 服务端视角：两次真实登录（凭据来自会话内存，测试服务端未校验哈希）。
    assert!(
        opts.seen_count(&Seen::Login) >= 2,
        "重连后应重新 LOGIN，实际服务端看到 {:?}",
        opts.seen()
    );

    session.shutdown();
}

#[tokio::test]
async fn 凭据被拒_停止重连不再尝试() {
    let dir = TempDir::new("session-reject");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (opts, _gate) = ServerOptions::new();
    opts.reject_login.store(true, Ordering::SeqCst);
    let addr = spawn_server(&identity, opts.clone()).await;
    let trust_path = dir.path().join("known_hosts.json");

    let (session, events) = CtrlSession::spawn(addr, trust_path, test_credentials("bob"));
    let events = collect(events);

    let rejected = wait_event(
        &events,
        |e| matches!(e, SessionEvent::LoginRejected { .. }),
        "LoginRejected",
        10,
    )
    .await;
    let SessionEvent::LoginRejected { code, message } = rejected else {
        unreachable!()
    };
    assert_eq!(code, 1001);
    assert_eq!(message, "用户名或密码错误");
    wait_event(
        &events,
        |e| matches!(e, SessionEvent::State(ConnState::Offline)),
        "Offline",
        10,
    )
    .await;

    // 重试是确定性失败的无意义循环：等过一个重连周期后，服务端应只看到 1 次登录。
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert_eq!(
        opts.seen_count(&Seen::Login),
        1,
        "凭据被拒后不应重试，实际服务端看到 {:?}",
        opts.seen()
    );

    session.shutdown();
}

#[tokio::test]
async fn 登录存储不可用1008_不进凭据终态_库恢复后自动登录成功() {
    let dir = TempDir::new("session-storage-1008");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (opts, _gate) = ServerOptions::new();
    opts.storage_down_login.store(true, Ordering::SeqCst);
    let addr = spawn_server(&identity, opts.clone()).await;
    let trust_path = dir.path().join("known_hosts.json");

    let (session, events) = CtrlSession::spawn(addr, trust_path, test_credentials("202600099"));
    let events = collect(events);

    // 首次 1008 应进入 Reconnecting，而不是 LoginRejected → Offline。
    wait_event(
        &events,
        |e| matches!(e, SessionEvent::State(ConnState::Reconnecting)),
        "Reconnecting",
        5,
    )
    .await;

    // 等过一个 3s 重连周期：服务端应已看到至少 2 次自动重试（未停重连）。
    tokio::time::sleep(Duration::from_millis(3600)).await;
    assert!(
        opts.seen_count(&Seen::Login) >= 2,
        "1008 应自动重试，实际服务端只看到 {} 次 LOGIN",
        opts.seen_count(&Seen::Login)
    );

    // 模拟 MongoDB 恢复：客户端必须在没有用户干预的情况下自动登录成功。
    opts.storage_down_login.store(false, Ordering::SeqCst);
    wait_event(
        &events,
        |e| matches!(e, SessionEvent::LoginOk { .. }),
        "库恢复后的 LoginOk",
        10,
    )
    .await;

    session.shutdown();
}

#[tokio::test]
async fn 指纹不符_不自动重连且不发登录帧() {
    let dir = TempDir::new("session-mismatch");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (opts, _gate) = ServerOptions::new();
    let addr = spawn_server(&identity, opts.clone()).await;
    let trust_path = dir.path().join("known_hosts.json");

    // 预置错误指纹：模拟"服务端换了证书"或"被冒充"。
    let mut store = TrustStore::open(&trust_path).expect("空存储应能打开");
    assert_eq!(
        store.decide(&addr, &"0".repeat(64)).expect("预置记录失败"),
        TrustDecision::FirstSeen
    );

    let (session, events) = CtrlSession::spawn(addr, trust_path, test_credentials("carol"));
    let events = collect(events);

    wait_event(
        &events,
        |e| matches!(e, SessionEvent::TlsMismatch { .. }),
        "TlsMismatch",
        10,
    )
    .await;
    wait_event(
        &events,
        |e| matches!(e, SessionEvent::State(ConnState::Offline)),
        "Offline",
        10,
    )
    .await;

    // 安全事件必须停下来：等过一个重连周期后，服务端只看到 1 次失败握手、0 次登录。
    tokio::time::sleep(Duration::from_millis(3500)).await;
    let seen = opts.seen();
    assert_eq!(
        seen.iter().filter(|s| **s == Seen::Conn).count(),
        1,
        "指纹不符后不应重试，实际服务端看到 {seen:?}"
    );
    assert!(
        !seen.contains(&Seen::Login),
        "指纹不符时一个业务帧都不该发出去"
    );

    session.shutdown();
}

#[tokio::test(start_paused = true)]
async fn 心跳_两次无Pong判掉线后自动重连() {
    let dir = TempDir::new("session-heartbeat");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (opts, _gate) = ServerOptions::new();
    let addr = spawn_server(&identity, opts.clone()).await;
    let trust_path = dir.path().join("known_hosts.json");

    let (session, events) = CtrlSession::spawn(addr, trust_path, test_credentials("dave"));
    let events = collect(events);

    wait_event(
        &events,
        |e| matches!(e, SessionEvent::LoginOk { .. }),
        "LoginOk",
        10,
    )
    .await;

    // 服务端进入黑洞模式：收 PING 不回。协议 §2.3：90s 无帧发 PING，
    // 连续两次无 PONG 判掉线。暂停时钟推进，IO 实时完成。
    opts.respond_pings.store(false, Ordering::SeqCst);
    for _ in 0..(90 * 3) {
        tokio::time::advance(Duration::from_secs(1)).await;
    }

    wait_event(
        &events,
        |e| matches!(e, SessionEvent::State(ConnState::Reconnecting)),
        "心跳判死后 Reconnecting",
        10,
    )
    .await;

    // 服务端应收到两次（第三次发出前后判死，第三次可能发出也可能未发出，
    // 但至少两次）PING；随后客户端重连并重新登录。
    assert!(
        opts.seen_count(&Seen::Ping) >= 2,
        "判死前应至少发出两次 PING，服务端看到 {:?}",
        opts.seen()
    );
    assert!(
        opts.seen_count(&Seen::Login) >= 2,
        "重连后应重新 LOGIN，服务端看到 {:?}",
        opts.seen()
    );

    session.shutdown();
}

#[tokio::test]
async fn 登出_回到Offline并停止会话() {
    let dir = TempDir::new("session-logout");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (opts, _gate) = ServerOptions::new();
    let addr = spawn_server(&identity, opts.clone()).await;
    let trust_path = dir.path().join("known_hosts.json");

    let (session, events) = CtrlSession::spawn(addr, trust_path, test_credentials("erin"));
    let events = collect(events);

    wait_event(
        &events,
        |e| matches!(e, SessionEvent::LoginOk { .. }),
        "LoginOk",
        10,
    )
    .await;

    session.logout();
    wait_event(
        &events,
        |e| matches!(e, SessionEvent::State(ConnState::Offline)),
        "登出后 Offline",
        10,
    )
    .await;

    // 登出后不再重连：服务端只看到一次登录。
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert_eq!(
        opts.seen_count(&Seen::Login),
        1,
        "登出后不应重连，实际服务端看到 {:?}",
        opts.seen()
    );
}

/// 预置一条脚本应答 + 起服务端 + 等登录成功的公共前置。
///
/// 返回的闸门必须由调用方持有（哪怕绑定成 `_gate`）：watch::Sender 一被 drop，
/// 所有 Receiver 的 changed() 立刻返回 Closed，服务端循环 break、连接全断——
/// 函数内局部变量活不到测试结束，这正是第一个版本「返回即断线」的根因。
async fn login_with_scripts(
    dir_tag: &str,
    setup: impl FnOnce(&ServerOptions),
) -> (
    TempDir,
    tokio::sync::watch::Sender<bool>,
    CtrlSession,
    Collector,
) {
    let dir = TempDir::new(dir_tag);
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (opts, gate) = ServerOptions::new();
    setup(&opts);
    let addr = spawn_server(&identity, opts.clone()).await;
    let trust_path = dir.path().join("known_hosts.json");

    let (session, events) = CtrlSession::spawn(addr, trust_path, test_credentials("alice"));
    let events = collect(events);

    wait_event(
        &events,
        |e| matches!(e, SessionEvent::LoginOk { .. }),
        "LoginOk",
        10,
    )
    .await;

    (dir, gate, session, events)
}

/// 请求发出去、服务端有脚本应答：`request()` 拿到解码后的应答消息（T2.6 主路径）。
#[tokio::test]
async fn 好友搜索请求_按期待类型拿到应答() {
    let (_dir, _gate, session, _events) = login_with_scripts("friend-search", |opts| {
        opts.script(
            TY_FRIEND_SEARCH,
            ControlMsg::FriendSearchResult(FriendSearchResult {
                items: vec![SearchItem {
                    user_id: "u_2".to_owned(),
                    username: Some("202600002".to_owned()),
                    nickname: "乙方".to_owned(),
                    avatar: None,
                    relation: Relation::None,
                }],
            }),
        );
    })
    .await;

    let reply = session
        .request(
            ControlMsg::FriendSearch(FriendSearch {
                keyword: "yi".to_owned(),
            }),
            Expect::Search,
        )
        .await
        .expect("搜索应有应答");

    let ControlMsg::FriendSearchResult(result) = reply else {
        panic!("应答类型不符：{reply:?}");
    };
    assert_eq!(result.items.len(), 1);
    assert_eq!(result.items[0].user_id, "u_2");
    assert_eq!(result.items[0].relation, Relation::None);
}

/// 服务端的推送帧（在线状态 / 好友申请）不走配对，直接转成前端事件。
#[tokio::test]
async fn 服务端推送_转成会话事件() {
    let (_dir, _gate, _session, events) = login_with_scripts("friend-push", |opts| {
        opts.queue_push(ControlMsg::Presence(Presence {
            user_id: "u_9".to_owned(),
            online: true,
        }));
        opts.queue_push(ControlMsg::FriendReq(FriendReq {
            from_user_id: "u_8".to_owned(),
            nickname: "丙".to_owned(),
            message: "加个好友".to_owned(),
        }));
    })
    .await;

    let presence = wait_event(
        &events,
        |e| matches!(e, SessionEvent::Presence { user_id, .. } if user_id == "u_9"),
        "Presence 事件",
        10,
    )
    .await;
    let SessionEvent::Presence { online, .. } = presence else {
        panic!("事件类型不符");
    };
    assert!(online);

    let request = wait_event(
        &events,
        |e| matches!(e, SessionEvent::FriendRequest { from_user_id, .. } if from_user_id == "u_8"),
        "FriendRequest 事件",
        10,
    )
    .await;
    let SessionEvent::FriendRequest {
        nickname, message, ..
    } = request
    else {
        panic!("事件类型不符");
    };
    assert_eq!(nickname, "丙");
    assert_eq!(message, "加个好友");
}

/// 好友改资料（`FRIEND_PROFILE(66)`）必须转成事件：T4.6 的"对方列表 1s 内变"
/// 完全依赖这条链路，漏掉映射的症状是"好友改了昵称，我这边一直是旧的"。
#[tokio::test]
async fn 好友资料变更_转成会话事件() {
    let (_dir, _gate, _session, events) = login_with_scripts("friend-profile-push", |opts| {
        opts.queue_push(ControlMsg::FriendProfile(FriendProfile {
            user_id: "u_7".to_owned(),
            nickname: "改名了".to_owned(),
            avatar: Some("a5".to_owned()),
            signature: Some("新签名".to_owned()),
        }));
    })
    .await;

    let event = wait_event(
        &events,
        |e| matches!(e, SessionEvent::FriendProfile { user_id, .. } if user_id == "u_7"),
        "FriendProfile 事件",
        10,
    )
    .await;

    let SessionEvent::FriendProfile {
        nickname,
        avatar,
        signature,
        ..
    } = event
    else {
        panic!("事件类型不符");
    };

    assert_eq!(nickname, "改名了");
    assert_eq!(avatar.as_deref(), Some("a5"));
    assert_eq!(signature.as_deref(), Some("新签名"));
}

/// 应答一直不来时调用方超时拿到 Timeout；服务端随后掐断连接的话，
/// 在途请求收到 ConnectionLost（而不是一直挂着），会话自动进入重连。
#[tokio::test]
async fn 请求超时后服务端掐线_在途请求立即失败并重连() {
    let dir = TempDir::new("friend-timeout");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (opts, gate) = ServerOptions::new();
    // 不给 FRIEND_SEARCH 预置脚本：服务端收到后沉默，客户端只能等超时。
    let addr = spawn_server(&identity, opts.clone()).await;
    let trust_path = dir.path().join("known_hosts.json");

    let (session, events) = CtrlSession::spawn(addr.clone(), trust_path, test_credentials("alice"));
    let events = collect(events);

    wait_event(
        &events,
        |e| matches!(e, SessionEvent::LoginOk { .. }),
        "LoginOk",
        10,
    )
    .await;

    let request = session.request(
        ControlMsg::FriendSearch(FriendSearch {
            keyword: "nobody".to_owned(),
        }),
        Expect::Search,
    );

    // 超时（5s）在闸门（立刻放下）之前就开始等：本用例真正要断言的是
    // 「连接被掐断时，挂着的请求拿到 ConnectionLost 而不是永远挂着」。
    let gate_handle = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = gate.send(false);
    });

    let result = request.await;
    gate_handle.abort();

    assert_eq!(
        result,
        Err(peerline_client_lib::net::ctrl_session::RequestError::ConnectionLost)
    );

    // 会话进入重连，说明连接死亡被正常感知。
    wait_event(
        &events,
        |e| matches!(e, SessionEvent::State(ConnState::Reconnecting)),
        "Reconnecting",
        10,
    )
    .await;
}

/// 登录成功后上报 P2P 端点：没有这一步，好友查我永远是 `online=false`，
/// 现象是"连不上"，而不是"不安全"——所以它必须有端到端用例守着。
#[tokio::test]
async fn 登录成功后上报P2P端点() {
    let dir = TempDir::new("session-endpoint");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (opts, _gate) = ServerOptions::new();
    let addr = spawn_server(&identity, opts.clone()).await;

    let endpoint = EndpointInfo {
        port: 51234,
        fingerprint: "ab".repeat(32),
    };

    let (_session, events) = CtrlSession::spawn_with_endpoint(
        addr,
        dir.path().join("known_hosts.json"),
        test_credentials("alice"),
        Some(endpoint.clone()),
    );
    let events = collect(events);

    wait_event(
        &events,
        |e| matches!(e, SessionEvent::LoginOk { .. }),
        "LoginOk",
        10,
    )
    .await;

    // 登录成功才是上报时机：未认证帧会被服务端守卫回 1003 并断开。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(Seen::Endpoint { port, fingerprint }) = opts
            .seen()
            .into_iter()
            .find(|item| matches!(item, Seen::Endpoint { .. }))
        {
            assert_eq!(port, endpoint.port, "上报的端口必须来自监听器");
            assert_eq!(
                fingerprint, endpoint.fingerprint,
                "上报的指纹必须是本机证书指纹"
            );
            break;
        }

        assert!(
            tokio::time::Instant::now() < deadline,
            "5 秒内没等到 ENDPOINT 帧，服务端实际收到：{:?}",
            opts.seen()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 反查走真实控制通道：请求 → 服务端应答 → 解析成闸门要的结果。
///
/// 闸门单测用的是假反查器，覆盖不到这一层；`Expect::Identify` 写错、
/// 或用错消息变体时，闸门会永远拿不到归属，表现为"所有 P2P 连接都被拒"。
#[tokio::test]
async fn 反查经控制通道拿到归属() {
    let dir = TempDir::new("session-identify");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (opts, _gate) = ServerOptions::new();
    let addr = spawn_server(&identity, opts.clone()).await;

    opts.script(
        TY_PEER_IDENTIFY_REQ,
        ControlMsg::PeerIdentify(PeerIdentify {
            user_id: Some("alice".to_owned()),
        }),
    );

    let fingerprint = "cd".repeat(32);
    let (session, events) = CtrlSession::spawn(
        addr,
        dir.path().join("known_hosts.json"),
        test_credentials("alice"),
    );
    let events = collect(events);

    wait_event(
        &events,
        |e| matches!(e, SessionEvent::LoginOk { .. }),
        "LoginOk",
        10,
    )
    .await;

    // 直接请求：验证 Expect::Identify 的配对规则。
    let reply = session
        .request(
            ControlMsg::PeerIdentifyReq(PeerIdentifyReq {
                cert_fingerprint: fingerprint.clone(),
            }),
            Expect::Identify,
        )
        .await
        .expect("反查请求失败");

    assert_eq!(
        reply,
        ControlMsg::PeerIdentify(PeerIdentify {
            user_id: Some("alice".to_owned()),
        })
    );

    // 经 CtrlResolver：这是生产路径（闸门实际调的就是它）。
    let slot = Arc::new(StdMutex::new(Some(session.clone())));
    let resolver = CtrlResolver::new(Arc::clone(&slot));
    assert_eq!(
        resolver.resolve(&fingerprint).await,
        Ok(Some("alice".to_owned()))
    );

    // 登出后槽位为空：反查一律"不可用"，闸门据此拒绝新连接（协议 §7.3）。
    slot.lock().expect("槽位锁中毒").take();
    assert_eq!(
        resolver.resolve(&fingerprint).await,
        Err(ResolveError::Unavailable)
    );

    session.shutdown();
}
