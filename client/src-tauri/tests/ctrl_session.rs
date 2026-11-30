//!
//! 中文用例名不满足 snake_case：测试专用，模块级放行。
#![allow(non_snake_case)]

//! 常驻会话的端到端测试：真 TLS 服务端 + 真登录往返 + 真断线重连。
//!
//! 服务端用一个「闸门」模拟杀进程与重启：闸门放下时，已有连接立即被掐断、
//! 新连接只 accept TCP 就丢弃——客户端看到的是 TLS 握手中途断流，与真实
//! "服务端挂了"的网络表现一致；闸门抬起来就是服务端恢复。
//! 不重绑端口：监听器全程存活，避免了"杀掉再重bind同端口"的 Windows 竞态。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use peerline_client_lib::net::ctrl_session::{ConnState, Credentials, CtrlSession, SessionEvent};
use peerline_client_lib::trust::{TrustDecision, TrustStore};
use peerline_protocol::frame::{read_frame, write_frame, Header};
use peerline_protocol::identity::Identity;
use peerline_protocol::msg::{ControlMsg, Empty, LoginErr, LoginOk};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio_rustls::TlsAcceptor;

mod common;
use common::{server_config, TempDir};

/// 消息类型号（协议 §3，与 fixtures 同源）。测试里不出现裸数字。
const TY_LOGIN: u8 = 1;
const TY_LOGIN_OK: u8 = 2;
const TY_LOGIN_ERR: u8 = 3;
const TY_PING: u8 = 18;
const TY_PONG: u8 = 19;

/// 服务端视角的事件记录，测试据此断言"服务端到底看到了什么"。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    /// 一次 TCP accept（含被闸门丢弃的）。
    Conn,
    /// 收到 LOGIN 帧。
    Login,
    /// 收到 PING 帧。
    Ping,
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
    seen: Arc<StdMutex<Vec<Seen>>>,
}

impl ServerOptions {
    fn new() -> (Self, watch::Sender<bool>) {
        let (up_tx, up_rx) = watch::channel(true);
        let opts = Self {
            up: up_rx,
            respond_pings: Arc::new(AtomicBool::new(true)),
            reject_login: Arc::new(AtomicBool::new(false)),
            seen: Arc::new(StdMutex::new(Vec::new())),
        };
        (opts, up_tx)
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
                let (header, _body) = frame;

                match header.ty {
                    TY_LOGIN => {
                        opts.push_seen(Seen::Login);
                        let (reply, ty) = if opts.reject_login.load(Ordering::SeqCst) {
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
                                    // token 格式随意：M1 服务端只签发不校验，测试也不校验。
                                    token: "t".repeat(64),
                                    nickname: "测试甲".to_owned(),
                                    avatar: None,
                                }),
                                TY_LOGIN_OK,
                            )
                        };
                        let payload = reply.encode().expect("应答编码失败");
                        write_frame(&mut stream, Header::new(ty, payload.len() as u32), &payload)
                            .await
                            .expect("应答写出失败");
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
