//! 常驻控制通道会话：连接 → 登录 → 心跳保活 → 断线自动重连并重登录。
//!
//! 与一次性探测（[`super::ctrl::ping`]）的分工：本模块管理**有凭据的长生命周期**，
//! 探测只回答"这个地址现在通不通"。两者共用 [`super::ctrl::establish_tls`]，
//! 信任判断（TOFU/pinning）只有一份实现。
//!
//! 状态机（对前端可见的四态，见 [`ConnState`]）：
//!
//! ```text
//! Connecting ──成功──▶ Connected ──断线──▶ Reconnecting ──3s──▶ Connecting
//!     │                    │                                        │
//!     ├─凭据被拒/指纹不符──▶ Offline（终态，不再自动重试）              │
//!     └─网络失败──────────▶ Reconnecting ◀───────────────────────────┘
//! ```
//!
//! 两条**不自动重连**的路径（改动前先想清楚为什么）：
//! 1. **指纹不符是安全事件**：静默循环等于反复向冒充者证明"这里有人在乎这个地址"，
//!    必须停下来让用户决策。
//! 2. **凭据被拒（1001/1003）是确定性失败**：错密码重试一百次还是错，只会把服务端的哈希算力
//!    白白烧掉。用户改密码后重新登录即可。
//!
//! 例外：`LOGIN_ERR` 带 `1008`（服务存储暂不可用）属临时故障，与网络断线一样走自动重连。
//!
//! 日志纪律：任何地方不得打印 `password_hash` / `token`（AGENTS §11）。

use std::collections::VecDeque;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use peerline_protocol::frame::{read_frame, write_frame, Header};
use peerline_protocol::msg::{ControlMsg, Empty, Endpoint, FriendItem, PeerIdentifyReq, PeerQuery};

use super::ctrl::{establish_tls, CtrlError};
use super::p2p::{PeerDirectory, PeerEndpointInfo, PeerResolver, ResolveError, ResolveResult};
use crate::trust::TrustStore;

/// 断线后的重连间隔（FR-C3：服务端恢复后 ≤10s 恢复在线，固定 3s + 建连耗时足够）。
pub const RECONNECT_INTERVAL: Duration = Duration::from_secs(3);

/// 登录应答超时。服务端要算一次 PBKDF2（约 10ms），留足余量。
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(5);

/// 服务存储不可用错误码（protocol §5）：登录收到它按可重试故障处理，不进凭据错误终态。
const STORAGE_UNAVAILABLE_CODE: u16 = 1008;

/// 90s 无任何帧则发 PING（协议 §2.3）。
pub const HEARTBEAT_AFTER: Duration = Duration::from_secs(90);

/// 连续两次 PING 没等到 PONG 判掉线（协议 §2.3）。
pub const MAX_UNANSWERED_PINGS: u32 = 2;

/// 对前端可见的连接状态（状态栏四态，FR-C4）。
///
/// `Default` 取 `Offline`：`SessionMirror`（见 `commands.rs`）在未登录时就是这个状态，
/// 有了它镜像可以直接 `Default::default()` 起步，不必写一遍四态里"最小"的那个。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnState {
    /// 未连接（未登录、已登出、或终态失败）。
    #[default]
    Offline,
    /// 正在建立连接（含首次登录）。
    Connecting,
    /// 已连接且已登录。
    Connected,
    /// 断线重连中。
    Reconnecting,
}

/// 会话凭据。`password_hash` 是客户端 PBKDF2 的派生结果（stage1），不是明文。
#[derive(Debug, Clone)]
pub struct Credentials {
    pub username: String,
    pub password_hash: String,
}

/// 本机 P2P 端点：登录成功后随 `ENDPOINT(6)` 上报给服务端。
///
/// 端口由系统分配（`bind(…, 0)`），指纹取自本机证书——两者都必须在**监听器起来之后**
/// 才能确定，所以不能写死在配置里。
#[derive(Debug, Clone)]
pub struct EndpointInfo {
    /// P2P 监听端口。
    pub port: u16,
    /// 本机证书指纹（64 位小写 hex），与 `PEER_IDENTIFY_REQ` 里传来的值同源。
    pub fingerprint: String,
}

/// 会话对外事件。经 `events.rs` 转发为 `域:动作` 命名的 Tauri 事件。
#[derive(Debug, Clone)]
pub enum SessionEvent {
    /// 连接状态变化。
    State(ConnState),
    /// 最近一次登录往返毫秒数（状态栏「已连接 · N ms」）。
    Rtt(u64),
    /// 登录成功。
    LoginOk {
        user_id: String,
        /// 自己的账号编号（`202600001` 这种）。老服务端不下发时为 `None`，
        /// 界面显示"未同步"——编号即登录名，没有它用户没法告诉别人自己是谁。
        username: Option<String>,
        nickname: String,
        avatar: Option<String>,
        /// 个性签名。设置页要用它回显当前值（否则用户看不到自己写过什么，
        /// 一保存就把签名覆盖成空串）。
        signature: Option<String>,
    },
    /// 服务端拒绝了凭据（1001 等）。终态：停止自动重连。
    LoginRejected { code: u16, message: String },
    /// 对端指纹与记录不符。终态：安全事件，不自动重连。
    TlsMismatch {
        expected: Option<String>,
        actual: Option<String>,
    },
    /// 信任存储本身坏了（文件损坏等）。终态：需要用户修复文件。
    TrustBroken { message: String },
    /// 收到好友申请（服务端推送，对方在线时即时到达）。
    FriendRequest {
        from_user_id: String,
        nickname: String,
        message: String,
    },
    /// 好友关系建立（同意后双方各收到一条，内容是**对方**的资料）。
    FriendAdded { friend: FriendItem },
    /// 某个好友上/下线。只会收到好友的，陌生人的上下线不广播。
    Presence { user_id: String, online: bool },
    /// 好友改了资料（`FRIEND_PROFILE(66)`）。
    ///
    /// 只推给**在线好友**（决策 D11）：离线好友下次 `FRIEND_LIST` 自然拿到新值，
    /// 不额外存"待推送"——那就是第二个离线队列。
    FriendProfile {
        user_id: String,
        nickname: String,
        avatar: Option<String>,
        signature: Option<String>,
    },
}

/// 用户在界面上的控制命令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionCommand {
    /// 应用主动登出：断开并停止重连循环，回到 Offline。
    Logout,
    /// 应用退出：结束会话任务。
    Shutdown,
}

/// 一次控制通道请求期待的应答类型。
///
/// 用变体名而不是裸 type 编号：配对发生在 `matches!` 里，编译器保证
/// 「新增消息忘了加配对规则」是编译期可见的枚举穷尽检查，而不是运行时静默丢弃。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// 发出 [`ControlMsg::FriendSearch`]，等 `FriendSearchResult`。
    Search,
    /// 发出 [`ControlMsg::FriendAdd`]，等 `FriendAddResult`。
    Add,
    /// 发出 [`ControlMsg::FriendPendingReq`]，等 `FriendPending`。
    Pending,
    /// 发出 [`ControlMsg::FriendAccept`]，等 `FriendAcceptResult`。
    Accept,
    /// 发出 [`ControlMsg::FriendReject`]，等 `FriendRejectResult`。
    Reject,
    /// 发出 [`ControlMsg::FriendListReq`]，等 `FriendListResp`。
    List,
    /// 发出 [`ControlMsg::PeerIdentifyReq`]，等 `PeerIdentify`。
    ///
    /// P2P 被动方的闸门用它反查对端指纹归属（协议 §7.2）。
    Identify,
    /// 发出 [`ControlMsg::PeerQuery`]，等 `PeerEndpoint`。
    ///
    /// P2P 发起方用它拿对端 ip / port / 指纹（协议 §7.1）。
    PeerQuery,
    /// 发出 [`ControlMsg::ProfileUpdate`]，等 `ProfileUpdated`。
    ///
    /// 资料更新是**带应答**的：成功才更新本地身份，失败必须让用户看到原因
    /// （比如昵称被服务端判为超长），不能"点了保存就当作改了"。
    ProfileUpdate,
    /// 发出 [`ControlMsg::ChangePassword`]，等 `ChangePasswordResult`。
    ///
    /// 成功之后服务端已撤销 token，本会话随后的业务帧会被 `1003` 拒绝——
    /// 命令层必须在收到 `ok` 后主动收掉会话，否则用户下一次操作像是"突然断了"。
    ChangePassword,
}

impl Expect {
    fn matches(&self, msg: &ControlMsg) -> bool {
        matches!(
            (self, msg),
            (Expect::Search, ControlMsg::FriendSearchResult(_))
                | (Expect::Add, ControlMsg::FriendAddResult(_))
                | (Expect::Pending, ControlMsg::FriendPending(_))
                | (Expect::Accept, ControlMsg::FriendAcceptResult(_))
                | (Expect::Reject, ControlMsg::FriendRejectResult(_))
                | (Expect::List, ControlMsg::FriendListResp(_))
                | (Expect::Identify, ControlMsg::PeerIdentify(_))
                | (Expect::PeerQuery, ControlMsg::PeerEndpoint(_))
                | (Expect::ProfileUpdate, ControlMsg::ProfileUpdated(_))
                | (Expect::ChangePassword, ControlMsg::ChangePasswordResult(_))
        )
    }
}

/// 请求层错误。命令层会把它映射成 `{ok: false, code, message}` 给前端。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestError {
    /// 没有可用会话（未登录 / 已登出 / 会话任务已终止）。
    NoSession,
    /// 等应答超时。连接会被服务端主动断开重连：晚到的应答可能与下一个请求错配，
    /// 与其赌时序，不如整条链接重来。
    Timeout,
    /// 连接断开（等待期间掉线 / 会话任务已死）。
    ConnectionLost,
}

/// 会话任务内部的一条待发出请求。
///
/// `msg` 在写上线路后即被消耗，等待中的只有「期待的应答类型 + 回执通道」，
/// 所以连接里真正挂起的是 [`PendingRequest`]。
struct OutboundRequest {
    msg: ControlMsg,
    expect: Expect,
    reply: oneshot::Sender<Result<ControlMsg, RequestError>>,
}

/// 已写上线路、正在等应答的请求。
struct PendingRequest {
    expect: Expect,
    reply: oneshot::Sender<Result<ControlMsg, RequestError>>,
}

/// 单条请求的应答超时。服务端处理好友操作是一次或两次 Mongo 查询，毫秒级；
/// 5 秒足够覆盖 TLS 传输与排队延迟。
pub const FRIEND_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// 常驻会话的句柄。命令通道是"尽力送达"：任务终止后发送失败被静默忽略——
/// 调用方此时要么也在退出，要么马上会收到 Offline 事件。
///
/// 可以 `Clone`：每个 Tauri 命令都要先从 `AppState` 的会话槽位取一份，
/// `Clone` 让"锁内取句柄、锁外等待应答"成立——`std::Mutex` 的 guard 不能跨 `.await`。
#[derive(Clone)]
pub struct CtrlSession {
    cmd_tx: mpsc::UnboundedSender<SessionCommand>,
    req_tx: mpsc::UnboundedSender<OutboundRequest>,
}

impl CtrlSession {
    /// 启动常驻会话任务。凭据是启动的必要条件：没有账号就没有常驻的意义。
    ///
    /// 返回事件接收端；调用方（`events.rs`）负责把它转发给前端，
    /// 测试则直接读它做断言。
    pub fn spawn(
        addr: String,
        trust_path: PathBuf,
        credentials: Credentials,
    ) -> (Self, mpsc::UnboundedReceiver<SessionEvent>) {
        Self::spawn_with_endpoint(addr, trust_path, credentials, None)
    }

    /// 启动会话，并在登录成功后上报 P2P 端点。
    ///
    /// 与 [`Self::spawn`] 分开而不是加参数：测试不关心端点上报（多数用例的 P2P
    /// 监听器根本不存在），但**生产必须有**——没有端点，好友查不到我，
    /// 现象是"连不上"，而不是"不安全"。
    pub fn spawn_with_endpoint(
        addr: String,
        trust_path: PathBuf,
        credentials: Credentials,
        endpoint: Option<EndpointInfo>,
    ) -> (Self, mpsc::UnboundedReceiver<SessionEvent>) {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (req_tx, req_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();

        tokio::spawn(run(
            addr,
            trust_path,
            credentials,
            endpoint,
            cmd_rx,
            req_rx,
            event_tx,
        ));

        (Self { cmd_tx, req_tx }, event_rx)
    }

    /// 应用主动登出。
    pub fn logout(&self) {
        let _ = self.cmd_tx.send(SessionCommand::Logout);
    }

    /// 应用退出前调用。
    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(SessionCommand::Shutdown);
    }

    /// 发出一条控制请求并等待对应应答。
    ///
    /// 超时不只是放弃：服务端侧会把这条链接断开重建——控制通道是串行协议，
    /// 晚到的应答可能与下一个请求错配，与其赌时序不如整条链接重来。
    pub async fn request(
        &self,
        msg: ControlMsg,
        expect: Expect,
    ) -> Result<ControlMsg, RequestError> {
        let (reply_tx, reply_rx) = oneshot::channel();

        self.req_tx
            .send(OutboundRequest {
                msg,
                expect,
                reply: reply_tx,
            })
            .map_err(|_| RequestError::ConnectionLost)?;

        match timeout(FRIEND_REQUEST_TIMEOUT, reply_rx).await {
            // serve 端正常回复。
            Ok(Ok(reply)) => reply,
            // serve 端在回复前就放弃了（连接断开时 drain）。
            Ok(Err(_dropped)) => Err(RequestError::ConnectionLost),
            // 本函数自己的超时。
            Err(_elapsed) => Err(RequestError::Timeout),
        }
    }
}

/// 上报本机 P2P 端点（`ENDPOINT(6)`）。
///
/// 这一帧**没有应答**：服务端要么收下、要么丢弃并记日志。所以失败只记日志不阻断会话——
/// 未上报的后果是好友查我拿到 `online=false`（表现为"连不上"），重连时还会再报一次。
///
/// `lan_ip` 发 `None`：服务端按连接的源地址填充，客户端自报的地址不被采信
/// （自报值能把好友引向第三方地址，见 `docs/tasks/M3.md` T3.1）。
async fn report_endpoint(stream: &mut super::ctrl::TlsStream, endpoint: &EndpointInfo) {
    let msg = ControlMsg::Endpoint(Endpoint {
        listen_port: endpoint.port,
        lan_ip: None,
        cert_fingerprint: endpoint.fingerprint.clone(),
    });

    let body = match msg.encode() {
        Ok(body) => body,
        Err(err) => {
            eprintln!("[cheers] 端点帧编码失败：{err}");
            return;
        }
    };

    if let Err(err) = write_frame(stream, Header::new(msg.ty(), body.len() as u32), &body).await {
        eprintln!("[cheers] 上报 P2P 端点失败：{err}");
    }
}

/// 把控制通道包装成 P2P 闸门需要的反查器（协议 §7.2 第 3 步）。
///
/// 用 `std::sync::Mutex` 而不是 tokio 的：只在取句柄时短暂持有，**绝不跨 `.await`**——
/// 跨 await 持 std 锁会阻塞整个运行时线程，那是最难复现的一类卡死。
///
/// 会话句柄是"当前登录的那个"：登出后槽位为空，反查一律返回 [`ResolveError::Unavailable`]，
/// 闸门按 fail-closed 拒绝新连接。这正是协议 §7.3 要的语义——控制通道断了就不该再放人进来。
pub struct CtrlResolver {
    session: Arc<Mutex<Option<CtrlSession>>>,
}

impl CtrlResolver {
    /// 用共享槽位构造。槽位与 `AppState.session` 是同一个。
    pub fn new(session: Arc<Mutex<Option<CtrlSession>>>) -> Self {
        Self { session }
    }
}

impl PeerResolver for CtrlResolver {
    fn resolve<'a>(
        &'a self,
        fingerprint: &'a str,
    ) -> Pin<Box<dyn Future<Output = ResolveResult> + Send + 'a>> {
        // 先把句柄取出来（克隆成拥有所有权的值），再进 async 块，避免持锁跨 await。
        let session = self.session.lock().ok().and_then(|slot| slot.clone());
        let fingerprint = fingerprint.to_owned();

        Box::pin(async move {
            let Some(session) = session else {
                return Err(ResolveError::Unavailable);
            };

            let request = ControlMsg::PeerIdentifyReq(PeerIdentifyReq {
                cert_fingerprint: fingerprint,
            });

            match session.request(request, Expect::Identify).await {
                Ok(ControlMsg::PeerIdentify(result)) => Ok(result.user_id),
                // 配对规则保证不会走到这里；真走到了说明 Expect 表写错，按不可用处理。
                Ok(_) => Err(ResolveError::Unavailable),
                Err(_) => Err(ResolveError::Unavailable),
            }
        })
    }
}

/// 把控制通道包装成发起方需要的端点查询器（`PEER_QUERY(16)` → `PEER_ENDPOINT(17)`）。
///
/// 与 [`CtrlResolver`] 共享同一个会话槽位、同样的"不跨 await 持锁"纪律，
/// 但方向相反：一个回答"连我的是谁"，一个回答"我要连的人在哪个地址"。
pub struct CtrlDirectory {
    session: Arc<Mutex<Option<CtrlSession>>>,
}

impl CtrlDirectory {
    /// 用共享槽位构造。槽位与 `AppState.session` 是同一个。
    pub fn new(session: Arc<Mutex<Option<CtrlSession>>>) -> Self {
        Self { session }
    }
}

impl PeerDirectory for CtrlDirectory {
    fn endpoint<'a>(
        &'a self,
        user_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<PeerEndpointInfo>, ResolveError>> + Send + 'a>>
    {
        let session = self.session.lock().ok().and_then(|slot| slot.clone());
        let user_id = user_id.to_owned();

        Box::pin(async move {
            let Some(session) = session else {
                return Err(ResolveError::Unavailable);
            };

            let request = ControlMsg::PeerQuery(PeerQuery { user_id });

            match session.request(request, Expect::PeerQuery).await {
                Ok(ControlMsg::PeerEndpoint(endpoint)) => {
                    if !endpoint.online {
                        // 不在线、未上报端点、不是好友——服务端按协议对三者同构作答。
                        return Ok(None);
                    }

                    // 在线却缺字段：服务端不该发这种包。当作端点不可用，
                    // 让调用方走"重查一次"的路径，而不是拿一个空地址去连。
                    let (Some(fingerprint), true) = (endpoint.cert_fingerprint, endpoint.port != 0)
                    else {
                        return Ok(None);
                    };

                    Ok(Some(PeerEndpointInfo {
                        ip: endpoint.ip,
                        port: endpoint.port,
                        fingerprint,
                    }))
                }
                Ok(_) => Err(ResolveError::Unavailable),
                Err(_) => Err(ResolveError::Unavailable),
            }
        })
    }
}

/// 会话任务主循环。状态转移全部经 `event_tx` 对外广播。
async fn run(
    addr: String,
    trust_path: PathBuf,
    credentials: Credentials,
    endpoint: Option<EndpointInfo>,
    mut cmd_rx: mpsc::UnboundedReceiver<SessionCommand>,
    mut req_rx: mpsc::UnboundedReceiver<OutboundRequest>,
    events: mpsc::UnboundedSender<SessionEvent>,
) {
    let _ = events.send(SessionEvent::State(ConnState::Connecting));

    loop {
        match connect_and_login(&addr, &trust_path, &credentials).await {
            Attempt::Connected {
                mut stream,
                rtt_ms,
                user_id,
                username,
                nickname,
                avatar,
                signature,
            } => {
                let _ = events.send(SessionEvent::State(ConnState::Connected));
                let _ = events.send(SessionEvent::Rtt(rtt_ms));
                let _ = events.send(SessionEvent::LoginOk {
                    user_id,
                    username,
                    nickname,
                    avatar,
                    signature,
                });

                // 先报端点再进 serve：反查是"别人连我"的路径，端点没上报时
                // 好友查到的只是 online=false，表现为"连不上"。
                if let Some(endpoint) = endpoint.as_ref() {
                    report_endpoint(stream.as_mut(), endpoint).await;
                }

                match serve(stream.as_mut(), &mut cmd_rx, &mut req_rx, &events).await {
                    Serve::Logout => {
                        let _ = events.send(SessionEvent::State(ConnState::Offline));
                        return;
                    }
                    Serve::Shutdown => return,
                    Serve::Died => {
                        // 落到下面的重连路径。
                        let _ = events.send(SessionEvent::State(ConnState::Reconnecting));
                    }
                }
            }
            Attempt::TlsMismatch { expected, actual } => {
                // 安全事件：停在这里。静默循环是给冒充者免费送信号。
                let _ = events.send(SessionEvent::TlsMismatch { expected, actual });
                let _ = events.send(SessionEvent::State(ConnState::Offline));
                return;
            }
            Attempt::LoginRejected { code, message } => {
                // 确定性失败：重试只会烧服务端哈希算力，停。
                let _ = events.send(SessionEvent::LoginRejected { code, message });
                let _ = events.send(SessionEvent::State(ConnState::Offline));
                return;
            }
            Attempt::TrustBroken { message } => {
                // 信任文件损坏需要人去修，重试没有任何意义。
                let _ = events.send(SessionEvent::TrustBroken { message });
                let _ = events.send(SessionEvent::State(ConnState::Offline));
                return;
            }
            Attempt::Network(err) => {
                eprintln!("[cheers] 连接失败，{RECONNECT_INTERVAL:?} 后重试：{err}");
                let _ = events.send(SessionEvent::State(ConnState::Reconnecting));
            }
        }

        // 重连等待期也必须响应命令：否则"杀服务端后用户想登出"会卡到永远。
        tokio::select! {
            _ = tokio::time::sleep(RECONNECT_INTERVAL) => {}
            cmd = cmd_rx.recv() => match cmd {
                None | Some(SessionCommand::Shutdown) => return,
                Some(SessionCommand::Logout) => {
                    let _ = events.send(SessionEvent::State(ConnState::Offline));
                    return;
                }
            },
        }

        let _ = events.send(SessionEvent::State(ConnState::Connecting));
    }
}

/// 一次「建连 + 登录」尝试的结果。
enum Attempt {
    Connected {
        // Box：Connected 比其他变体大一个 TLS 流的量级，装箱让 enum 整体保持小尺寸。
        stream: Box<super::ctrl::TlsStream>,
        rtt_ms: u64,
        user_id: String,
        username: Option<String>,
        nickname: String,
        avatar: Option<String>,
        signature: Option<String>,
    },
    TlsMismatch {
        expected: Option<String>,
        actual: Option<String>,
    },
    LoginRejected {
        code: u16,
        message: String,
    },
    TrustBroken {
        message: String,
    },
    /// 网络层失败（超时、拒绝连接、握手失败等）：可重试。
    Network(String),
}

/// 建连并发送 LOGIN，等 LOGIN_OK / LOGIN_ERR。
async fn connect_and_login(addr: &str, trust_path: &PathBuf, credentials: &Credentials) -> Attempt {
    let mut store = match TrustStore::open(trust_path) {
        Ok(store) => store,
        Err(err) => {
            return Attempt::TrustBroken {
                message: err.to_string(),
            }
        }
    };

    let (mut stream, _fingerprint, _decision) = match establish_tls(addr, &mut store).await {
        Ok(ok) => ok,
        Err(CtrlError::Trust(crate::trust::TrustError::Mismatch { expected, actual })) => {
            return Attempt::TlsMismatch {
                expected: Some(expected),
                actual: Some(actual),
            };
        }
        Err(CtrlError::FingerprintMismatch) => {
            // pinning 校验器在握手期就拒绝了：拿不到对端证书，actual 记 None。
            return Attempt::TlsMismatch {
                expected: store.expected(addr).map(str::to_owned),
                actual: None,
            };
        }
        Err(err) => return Attempt::Network(err.to_string()),
    };

    // TOFU 首次连接后把地址→指纹落盘由 establish_tls 内的 decide 完成；
    // 这里只需要登录。
    let login = ControlMsg::Login(peerline_protocol::msg::Login {
        username: credentials.username.clone(),
        password_hash: credentials.password_hash.clone(),
    });
    let body = match login.encode() {
        Ok(body) => body,
        Err(err) => return Attempt::Network(format!("登录帧编码失败：{err}")),
    };

    let started = Instant::now();
    let header = Header::new(login.ty(), body.len() as u32);
    if let Err(err) = timeout(LOGIN_TIMEOUT, write_frame(&mut stream, header, &body)).await {
        return Attempt::Network(format!("登录帧发送失败：{err}"));
    }

    // 服务端要算一次 PBKDF2 才能应答；等到的第一帧应当是 LOGIN_OK / LOGIN_ERR。
    let deadline = Instant::now() + LOGIN_TIMEOUT;
    loop {
        let read = tokio::time::sleep_until(deadline.into());
        tokio::pin!(read);
        tokio::select! {
            _ = &mut read => return Attempt::Network("登录应答超时".to_owned()),
            frame = read_frame(&mut stream) => match frame {
                Ok((header, payload)) => match ControlMsg::decode(header.ty, &payload) {
                    Ok(Some(ControlMsg::LoginOk(ok))) => {
                        return Attempt::Connected {
                            stream: Box::new(stream),
                            rtt_ms: started.elapsed().as_millis() as u64,
                            user_id: ok.user_id,
                            username: ok.username,
                            nickname: ok.nickname,
                            avatar: ok.avatar,
                            signature: ok.signature,
                        };
                    }
                    Ok(Some(ControlMsg::LoginErr(err))) => {
                        // 1008 是服务存储暂不可用（MongoDB 抖动），不是密码错：走可重试分支，
                        // 3s 后自动重连，库恢复后用户无需重新输密码（协议 §3.3 / §5）。
                        if err.code == STORAGE_UNAVAILABLE_CODE {
                            return Attempt::Network(format!("服务端存储暂不可用：{}", err.message));
                        }
                        return Attempt::LoginRejected { code: err.code, message: err.message };
                    }
                    // 其他帧（如插队的 PONG）：丢弃继续等，连接还在。
                    _ => continue,
                },
                Err(err) => return Attempt::Network(format!("登录应答读取失败：{err}")),
            },
        }
    }
}

/// Connected 阶段的去向。
enum Serve {
    /// 用户主动登出。
    Logout,
    /// 应用退出。
    Shutdown,
    /// 连接死亡（IO 错误 / 心跳判死）。
    Died,
}

/// 已连接阶段的读写循环：命令、请求、入站帧、心跳四路 select。
///
/// 请求-应答配对规则：控制通道是**单连接串行协议**——同一时刻只有一个未完成请求，
/// 后续请求排队，应答按 FIFO 顶上。推送帧（好友申请 / 关系建立 / 上下线）不走配对，
/// 直接转 [`SessionEvent`] 给前端。
async fn serve(
    stream: &mut super::ctrl::TlsStream,
    cmd_rx: &mut mpsc::UnboundedReceiver<SessionCommand>,
    req_rx: &mut mpsc::UnboundedReceiver<OutboundRequest>,
    events: &mpsc::UnboundedSender<SessionEvent>,
) -> Serve {
    let mut next_check = Instant::now() + HEARTBEAT_AFTER;
    let mut unanswered: u32 = 0;
    let mut pending: Option<PendingRequest> = None;
    let mut queue: VecDeque<OutboundRequest> = VecDeque::new();

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => match cmd {
                None | Some(SessionCommand::Shutdown) => {
                    abandon(pending.take(), &mut queue);
                    return Serve::Shutdown;
                }
                Some(SessionCommand::Logout) => {
                    abandon(pending.take(), &mut queue);
                    return Serve::Logout;
                }
            },

            req = req_rx.recv() => match req {
                // 所有外部句柄都被 drop（登出取走了槽位）：让位给 run 的收尾逻辑。
                None => {
                    abandon(pending.take(), &mut queue);
                    return Serve::Shutdown;
                }
                Some(req) => {
                    let OutboundRequest { msg, expect, reply } = req;
                    if pending.is_none() {
                        if dispatch_request(stream, msg).await.is_err() {
                            let _ = reply.send(Err(RequestError::ConnectionLost));
                            return Serve::Died;
                        }
                        pending = Some(PendingRequest { expect, reply });
                    } else {
                        // 上一个还没等到应答：排队，应答到达时按 FIFO 顶上。
                        queue.push_back(OutboundRequest { msg, expect, reply });
                    }
                }
            },

            frame = read_frame(stream) => match frame {
                Ok((header, payload)) => {
                    // 任何入站帧都证明链路活着：重置心跳计数与计时。
                    next_check = Instant::now() + HEARTBEAT_AFTER;
                    unanswered = 0;

                    // 畸形帧在 if let 的 else 侧被丢弃：保留连接（协议 §2.3），不中断循环。
                    if let Ok(Some(msg)) = ControlMsg::decode(header.ty, &payload) {
                        // 是当前请求的应答吗？
                        if let Some(p) = pending.as_ref() {
                            if p.expect.matches(&msg) {
                                let p = pending.take().expect("刚做过 None 检查");
                                if p.reply.send(Ok(msg)).is_err() {
                                    // 调用方已经超时放弃。晚到的应答可能与
                                    // 排队中的下一个请求错配——帧序不再可信，
                                    // 断开重连是最干净的止损。
                                    abandon(None, &mut queue);
                                    return Serve::Died;
                                }

                                // 队首请求立刻顶上，不让下一个调用方多等一轮事件循环。
                                if let Some(next) = queue.pop_front() {
                                    let OutboundRequest { msg, expect, reply } = next;
                                    if dispatch_request(stream, msg).await.is_err() {
                                        let _ = reply.send(Err(RequestError::ConnectionLost));
                                        abandon(None, &mut queue);
                                        return Serve::Died;
                                    }
                                    pending = Some(PendingRequest { expect, reply });
                                }
                                continue;
                            }
                        }

                        // 服务端推送 → 转事件；其余帧（PONG / 未知类型）按协议 §2.3 丢弃。
                        if let Some(event) = push_to_event(&msg) {
                            let _ = events.send(event);
                        }
                    }
                }
                Err(_) => {
                    abandon(pending.take(), &mut queue);
                    return Serve::Died;
                }
            },

            _ = tokio::time::sleep_until(next_check.into()) => {
                // 90s 无任何帧 → 发 PING；连续两次无 PONG 判掉线（协议 §2.3）。
                if unanswered >= MAX_UNANSWERED_PINGS {
                    abandon(pending.take(), &mut queue);
                    return Serve::Died;
                }

                let ping = ControlMsg::Ping(Empty {});
                match ping.encode() {
                    Ok(body) => {
                        let header = Header::new(ping.ty(), body.len() as u32);
                        if write_frame(stream, header, &body).await.is_err() {
                            abandon(pending.take(), &mut queue);
                            return Serve::Died;
                        }
                    }
                    Err(_) => {
                        abandon(pending.take(), &mut queue);
                        return Serve::Died;
                    }
                }
                unanswered += 1;
                // PING 自己不算"收到帧"：下一次检查从现在再等一个完整周期，
                // 否则 PING#1 发出后下一次 select 会立刻到期。
                next_check = Instant::now() + HEARTBEAT_AFTER;
            }
        }
    }
}

/// 把一条请求写上线路。编码失败按连接失败处理（能构造出来的消息不该编不过）。
async fn dispatch_request(
    stream: &mut super::ctrl::TlsStream,
    msg: ControlMsg,
) -> Result<(), std::io::Error> {
    let body = msg
        .encode()
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string()))?;
    let header = Header::new(msg.ty(), body.len() as u32);
    write_frame(stream, header, &body).await
}

/// 服务端推送 → 前端事件。其余帧返回 `None`（丢弃，向前兼容）。
fn push_to_event(msg: &ControlMsg) -> Option<SessionEvent> {
    match msg {
        ControlMsg::FriendReq(r) => Some(SessionEvent::FriendRequest {
            from_user_id: r.from_user_id.clone(),
            nickname: r.nickname.clone(),
            message: r.message.clone(),
        }),
        ControlMsg::FriendAdded(a) => Some(SessionEvent::FriendAdded {
            friend: a.friend.clone(),
        }),
        ControlMsg::Presence(p) => Some(SessionEvent::Presence {
            user_id: p.user_id.clone(),
            online: p.online,
        }),
        ControlMsg::FriendProfile(p) => Some(SessionEvent::FriendProfile {
            user_id: p.user_id.clone(),
            nickname: p.nickname.clone(),
            avatar: p.avatar.clone(),
            signature: p.signature.clone(),
        }),
        _ => None,
    }
}

/// 会话即将结束：所有在途请求（含排队中的）都必须拿到明确答复，
/// 否则调用方的 `request()` 会白等到自身超时，多挂 5 秒。
fn abandon(pending: Option<PendingRequest>, queue: &mut VecDeque<OutboundRequest>) {
    if let Some(p) = pending {
        let _ = p.reply.send(Err(RequestError::ConnectionLost));
    }
    for req in queue.drain(..) {
        let _ = req.reply.send(Err(RequestError::ConnectionLost));
    }
}
