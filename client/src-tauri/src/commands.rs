//! Tauri 命令层：前端能调到的 Rust 能力全部在这里登记。
//!
//! 一条纪律：命令只做「参数校验 → 调下层 → 转成前端友好结构」，
//! 不放业务逻辑。这样 `net` / `trust` 都能被单测直接调用，不必起一个窗口。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::State;

use peerline_protocol::identity::Identity;
use peerline_protocol::msg::{
    ControlMsg, Empty, FriendAccept, FriendAdd, FriendItem, FriendReject, FriendSearch,
    PendingItem, SearchItem,
};

use crate::net::ctrl;
use crate::net::ctrl_session::{CtrlDirectory, CtrlSession, Expect, RequestError};
use crate::net::p2p::{connect_peer, ConnectError, SelfProfile};
use crate::net::session::{MsgEvent, P2pHub};
use crate::store::local::{ConversationSummary, StoredMessage};
use crate::store::LocalStore;
use crate::trust::TrustStore;

/// 本机 P2P 监听器的句柄。
///
/// 端口与指纹必须由监听器给出（端口由系统分配），所以登录前要先把它起来。
/// 监听器本身是独立任务，`shutdown` 一变化就退出——应用退出时靠它收尾。
pub struct P2pHandle {
    /// 实际监听端口，随 `ENDPOINT(6)` 上报。
    pub port: u16,
    /// 本机证书指纹，同样是上报内容。
    pub fingerprint: String,
    /// 停止信号。
    pub shutdown: tokio::sync::watch::Sender<bool>,
}

/// 应用级状态。
///
/// 信任存储是文件，两次首次连接同时写会互相覆盖，因此用一把异步锁串行化。
/// 用 `tokio::sync::Mutex` 而不是 `std` 的：这里要在 `.await` 期间持锁。
pub struct AppState {
    pub(crate) trust_path: PathBuf,
    pub(crate) lock: tokio::sync::Mutex<()>,
    /// 常驻控制通道会话。`std::sync::Mutex` 就够：只在命令边界短暂持有，
    /// 从不在 `.await` 期间持锁（会话任务自己长驻后台，不占这把锁）。
    /// 凭据在会话任务里，这里只存句柄——登出 = 收回句柄，凭据随任务终止消失。
    ///
    /// `Arc` 是为了让 P2P 闸门的反查器共享同一个槽位：它要在每条入站连接上
    /// 问"现在登录的是谁"，而不是各自持有一份可能过期的句柄。
    pub(crate) session: Arc<Mutex<Option<CtrlSession>>>,
    /// P2P 监听器。用 `tokio::sync::Mutex`：启动过程里有 `bind().await`，
    /// 持锁跨 await 才能避免并发登录各起一个监听器。
    pub(crate) p2p: tokio::sync::Mutex<Option<P2pHandle>>,
    /// 本机在 P2P 握手中要声明的身份。登录成功后由事件转发任务写入——
    /// 监听器先起、身份后填，未填时闸门拒新连接（`local_not_ready`）。
    pub(crate) profile: Arc<tokio::sync::RwLock<Option<SelfProfile>>>,
    /// 本地库。连不上时为 `None`：历史不可用不等于不能登录。
    pub(crate) store: Arc<tokio::sync::RwLock<Option<LocalStore>>>,
    /// P2P 会话中心：连接池、发送、ACK、补发都在这儿。
    pub(crate) hub: P2pHub,
    /// 消息事件的接收端，第一次登录时交给转发任务（只需交接一次）。
    pub(crate) msg_rx: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<MsgEvent>>>,
}

impl AppState {
    /// 用给定的信任存储路径构造状态。
    pub fn new(trust_path: PathBuf) -> Self {
        let owner = Arc::new(tokio::sync::RwLock::new(None));
        let store = Arc::new(tokio::sync::RwLock::new(None));
        let (msg_tx, msg_rx) = tokio::sync::mpsc::unbounded_channel();

        Self {
            trust_path,
            lock: tokio::sync::Mutex::new(()),
            session: Arc::new(Mutex::new(None)),
            p2p: tokio::sync::Mutex::new(None),
            profile: Arc::clone(&owner),
            store: Arc::clone(&store),
            hub: P2pHub::new(owner, store, msg_tx),
            msg_rx: Mutex::new(Some(msg_rx)),
        }
    }

    /// 本地库不可用时仍是 `None`；调用方据此说"历史暂不可用"，而不是报错。
    pub(crate) async fn local_store(&self) -> Option<LocalStore> {
        self.store.read().await.clone()
    }
}

/// 探测结果。字段可缺省，前端只需要判断 `ok` 与 `code`。
#[derive(Debug, Clone, Serialize)]
pub struct PingResult {
    /// 是否连上并通过了指纹校验、拿到 PONG。
    pub ok: bool,

    /// 心跳往返毫秒数（不含握手）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u64>,

    /// 对端证书指纹（64 位小写 hex）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,

    /// 本次是否首次记录该地址。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_seen: Option<bool>,

    /// 稳定错误码，前端据此选文案。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,

    /// 面向用户的错误说明。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl PingResult {
    fn failure(code: &'static str, error: impl Into<String>) -> Self {
        Self {
            ok: false,
            rtt_ms: None,
            fingerprint: None,
            first_seen: None,
            code: Some(code),
            error: Some(error.into()),
        }
    }
}

/// 连接服务端并测一次心跳往返。
///
/// 首次连接会把对端指纹记入信任存储；已记录时严格比对，不一致直接失败。
///
/// 返回 `Result` 是 Tauri 的要求（异步命令带引用参数时必须有错误位）；
/// 业务失败仍走 `Ok(PingResult { ok: false, .. })`，让前端拿到结构化字段而不是异常。
#[tauri::command]
pub async fn ping_server(state: State<'_, AppState>, addr: String) -> Result<PingResult, String> {
    let addr = addr.trim().to_owned();
    if addr.is_empty() {
        return Ok(PingResult::failure("invalid_addr", "服务端地址为空"));
    }

    // 同一时刻只允许一条探测走到文件写入，避免两次首次连接互相覆盖信任记录。
    let _guard = state.lock.lock().await;

    let mut store = match TrustStore::open(&state.trust_path) {
        Ok(store) => store,
        // 带上路径：信任记录坏了的时候，用户唯一能做的动作就是去检查这个文件
        Err(err) => {
            return Ok(PingResult::failure(
                "trust_storage",
                format!("{err}（{}）", state.trust_path.display()),
            ))
        }
    };

    Ok(match ctrl::ping(&addr, &mut store).await {
        Ok(report) => PingResult {
            ok: true,
            rtt_ms: Some(report.rtt_ms),
            fingerprint: Some(report.fingerprint),
            first_seen: Some(report.first_seen),
            code: None,
            error: None,
        },
        Err(err) => PingResult::failure(err.code(), err.to_string()),
    })
}

// ---------------------------------------------------------------------------
// 好友域（T2.6）：命令只做「取会话 → 发请求 → 转前端结构」。
// ---------------------------------------------------------------------------

/// 好友操作（申请 / 同意 / 拒绝）的统一返回。字段与协议的 `FriendOpResult` 同构。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendOpReply {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl FriendOpReply {
    fn from_op(result: peerline_protocol::msg::FriendOpResult) -> Self {
        Self {
            ok: result.ok,
            code: result.code,
            message: result.message,
        }
    }

    fn failure(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            code: None,
            message: Some(message.into()),
        }
    }
}

/// 搜索结果。`items` 里的 `relation` 原样透传（`none / friend / pending_out / pending_in`）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendSearchReply {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub items: Vec<SearchItem>,
}

/// 待处理申请列表。`ts` 是申请时间的 Unix 秒。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendPendingReply {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub items: Vec<PendingItem>,
}

/// 好友列表。`online` 来自服务端的在线目录。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendListReply {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub items: Vec<FriendItem>,
}

/// 取一个可用的会话句柄。
///
/// 必须在锁内 `clone` 然后立刻放锁：`request()` 要 `.await`，
/// 而 `std::Mutex` 的 guard 不能跨 await——拿着句柄在锁外等应答，锁早就还了。
fn session_handle(state: &AppState) -> Result<CtrlSession, String> {
    let slot = state.session.lock().expect("会话槽位锁中毒");
    slot.as_ref()
        .cloned()
        .ok_or_else(|| "尚未登录，无法执行好友操作".to_owned())
}

/// 把 `request()` 的三种失败映射成用户能看懂的话。
///
/// 超时的文案不写「网络慢」：超时发生时服务端侧已经把连接断开重建，
/// 用户重试一次就会走新连接，说「请重试」比说「网络慢」更接近真相。
fn request_error_message(err: RequestError) -> String {
    match err {
        RequestError::NoSession => "尚未登录，无法执行好友操作".to_owned(),
        RequestError::Timeout => "请求超时，请重试".to_owned(),
        RequestError::ConnectionLost => "连接已断开，请稍后重试".to_owned(),
    }
}

/// 按用户名搜索用户（FR-F1）。精确匹配排最前，每条带与我的关系标注。
#[tauri::command]
pub async fn friend_search(
    state: State<'_, AppState>,
    keyword: String,
) -> Result<FriendSearchReply, String> {
    let keyword = keyword.trim().to_owned();
    if keyword.is_empty() {
        // 空关键词直接本地短路：省一次网络往返，界面也少闪一次加载态。
        return Ok(FriendSearchReply {
            ok: true,
            code: None,
            message: None,
            items: Vec::new(),
        });
    }

    let session = session_handle(&state)?;
    let request = ControlMsg::FriendSearch(FriendSearch { keyword });

    match session.request(request, Expect::Search).await {
        Ok(ControlMsg::FriendSearchResult(result)) => Ok(FriendSearchReply {
            ok: true,
            code: None,
            message: None,
            items: result.items,
        }),
        Ok(_) => Ok(FriendSearchReply {
            ok: false,
            code: None,
            message: Some("服务端应答类型不符".to_owned()),
            items: Vec::new(),
        }),
        Err(err) => Err(request_error_message(err)),
    }
}

/// 发送好友申请（FR-F2）。可附验证消息（≤100 字符）。
#[tauri::command]
pub async fn friend_add(
    state: State<'_, AppState>,
    to_user_id: String,
    message: String,
) -> Result<FriendOpReply, String> {
    let session = session_handle(&state)?;
    let request = ControlMsg::FriendAdd(FriendAdd {
        to_user_id: to_user_id.trim().to_owned(),
        message: message.trim().to_owned(),
    });

    match session.request(request, Expect::Add).await {
        Ok(ControlMsg::FriendAddResult(result)) => Ok(FriendOpReply::from_op(result)),
        Ok(_) => Ok(FriendOpReply::failure("服务端应答类型不符")),
        Err(err) => Err(request_error_message(err)),
    }
}

/// 拉取待我处理的好友申请（FR-F5）。登录后与收到 `friend:req` 推送时各拉一次。
#[tauri::command]
pub async fn friend_pending(state: State<'_, AppState>) -> Result<FriendPendingReply, String> {
    let session = session_handle(&state)?;
    let request = ControlMsg::FriendPendingReq(Empty {});

    match session.request(request, Expect::Pending).await {
        Ok(ControlMsg::FriendPending(result)) => Ok(FriendPendingReply {
            ok: true,
            code: None,
            message: None,
            items: result.items,
        }),
        Ok(_) => Ok(FriendPendingReply {
            ok: false,
            code: None,
            message: Some("服务端应答类型不符".to_owned()),
            items: Vec::new(),
        }),
        Err(err) => Err(request_error_message(err)),
    }
}

/// 同意一条好友申请（FR-F3）。成功后双方都会收到 `friend:added` 推送。
#[tauri::command]
pub async fn friend_accept(
    state: State<'_, AppState>,
    from_user_id: String,
) -> Result<FriendOpReply, String> {
    let session = session_handle(&state)?;
    let request = ControlMsg::FriendAccept(FriendAccept {
        from_user_id: from_user_id.trim().to_owned(),
    });

    match session.request(request, Expect::Accept).await {
        Ok(ControlMsg::FriendAcceptResult(result)) => Ok(FriendOpReply::from_op(result)),
        Ok(_) => Ok(FriendOpReply::failure("服务端应答类型不符")),
        Err(err) => Err(request_error_message(err)),
    }
}

/// 拒绝一条好友申请（FR-F3）。不通知申请方。
#[tauri::command]
pub async fn friend_reject(
    state: State<'_, AppState>,
    from_user_id: String,
) -> Result<FriendOpReply, String> {
    let session = session_handle(&state)?;
    let request = ControlMsg::FriendReject(FriendReject {
        from_user_id: from_user_id.trim().to_owned(),
    });

    match session.request(request, Expect::Reject).await {
        Ok(ControlMsg::FriendRejectResult(result)) => Ok(FriendOpReply::from_op(result)),
        Ok(_) => Ok(FriendOpReply::failure("服务端应答类型不符")),
        Err(err) => Err(request_error_message(err)),
    }
}

/// 拉取好友列表（FR-F4）。登录后与收到 `friend:presence` 推送时各拉一次。
#[tauri::command]
pub async fn friend_list(state: State<'_, AppState>) -> Result<FriendListReply, String> {
    let session = session_handle(&state)?;
    let request = ControlMsg::FriendListReq(Empty {});

    match session.request(request, Expect::List).await {
        Ok(ControlMsg::FriendListResp(result)) => Ok(FriendListReply {
            ok: true,
            code: None,
            message: None,
            items: result.items,
        }),
        Ok(_) => Ok(FriendListReply {
            ok: false,
            code: None,
            message: Some("服务端应答类型不符".to_owned()),
            items: Vec::new(),
        }),
        Err(err) => Err(request_error_message(err)),
    }
}

/// 建连失败的原因。`Connect` 里包着传输层的分类，`NotReady` / `Identity`
/// 是「本机还没准备好」，两者的用户动作不同（等一下 vs 修环境）。
#[derive(Debug)]
pub enum LinkError {
    /// 本机尚未登录（身份槽位为空）。
    NotReady,
    /// 本机证书读写失败。
    Identity(String),
    /// 建连过程中的网络/协议/安全失败。
    Connect(ConnectError),
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotReady => write!(f, "尚未登录"),
            Self::Identity(detail) => write!(f, "本机身份不可用：{detail}"),
            Self::Connect(err) => write!(f, "{err}"),
        }
    }
}

/// 确保到某位好友的 P2P 连接可用：已在线直接复用，否则发起连接并交给会话中心。
///
/// 抽成公共函数是因为有**两个**入口：用户点开会话（`p2p_ensure_session`）、
/// 好友上线唤醒补发（`events.rs`）。两处各写一遍的话，「连上要 attach」
/// 这种关键副作用迟早有一处漏掉——漏了就是「连上了但离线消息永远补不出去」。
///
/// 返回 `Ok(None)` 表示双端同时发起、本端被判负（那条已主动关闭，不是错误）。
pub async fn ensure_link(
    session: &Arc<Mutex<Option<CtrlSession>>>,
    profile: &Arc<tokio::sync::RwLock<Option<SelfProfile>>>,
    hub: &P2pHub,
    friend_id: &str,
) -> Result<Option<crate::net::p2p::Role>, LinkError> {
    let Some(local) = profile.read().await.clone() else {
        return Err(LinkError::NotReady);
    };

    let identity = Identity::load_or_create(crate::config::identity_dir())
        .map_err(|err| LinkError::Identity(err.to_string()))?;

    let directory = CtrlDirectory::new(Arc::clone(session));

    match connect_peer(&directory, &identity, &local, friend_id).await {
        Ok(Some(link)) => {
            let role = link.role();
            // 交给会话中心：拆读写、起读循环、顺手补发离线队列。
            hub.attach(link).await;
            Ok(Some(role))
        }
        Ok(None) => Ok(None),
        Err(err) => Err(LinkError::Connect(err)),
    }
}

/// 建立到指定好友的 P2P 连接（T3.4）。
///
/// 返回 `ok: true` 表示连接已进池、可以发消息；`role` 说明这条是本端发起还是接下的。
/// 各失败码对应界面上一句不同的话——把「对方不在线」和「指纹不符」都说成「发送失败」，
/// 就等于把安全事件藏进网络噪音里（architecture §6）。
#[tauri::command]
pub async fn p2p_ensure_session(
    state: State<'_, AppState>,
    friend_id: String,
) -> Result<P2pReply, String> {
    let friend_id = friend_id.trim().to_owned();
    if friend_id.is_empty() {
        return Ok(P2pReply::failure("invalid_target", "目标用户不能为空"));
    }

    if state.hub.is_online(&friend_id).await {
        return Ok(P2pReply::ready(crate::net::p2p::Role::Initiator));
    }

    match ensure_link(&state.session, &state.profile, &state.hub, &friend_id).await {
        Ok(Some(role)) => Ok(P2pReply::ready(role)),

        // 判负的那条已经主动关闭，对端发起的那条会正常到达。这不是错误，
        // 但也不能说「已连接」——如实告诉调用方「这条被去重了」。
        Ok(None) => Ok(P2pReply::failure(
            "duplicate_connection",
            "与对端同时发起了连接，已释放冗余的那条",
        )),

        Err(LinkError::NotReady) => {
            Ok(P2pReply::failure("not_logged_in", "尚未登录，无法建立直连"))
        }
        Err(LinkError::Identity(detail)) => Ok(P2pReply::failure("identity_unavailable", detail)),
        Err(LinkError::Connect(err)) => Ok(P2pReply::from_error(err)),
    }
}

/// P2P 建连结果。前端按 `code` 选文案，不解析 `message`。
#[derive(Debug, Clone, Serialize)]
pub struct P2pReply {
    /// 连接是否可用。
    pub ok: bool,

    /// 稳定错误码；成功时为 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,

    /// 面向用户的说明。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,

    /// `initiator` / `acceptor`：这条连接是谁发起的。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<&'static str>,
}

impl P2pReply {
    fn ready(role: crate::net::p2p::Role) -> Self {
        Self {
            ok: true,
            code: None,
            message: None,
            role: Some(if role.is_initiator() {
                "initiator"
            } else {
                "acceptor"
            }),
        }
    }

    fn failure(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            code: Some(code),
            message: Some(message.into()),
            role: None,
        }
    }

    /// 把建连错误翻译成前端码。分类的意义在于"用户下一步该做什么"不同。
    fn from_error(err: ConnectError) -> Self {
        match err {
            ConnectError::Offline => Self::failure("offline", "对方不在线，无法建立直连"),
            ConnectError::DirectoryUnavailable => {
                Self::failure("directory_unavailable", "控制通道不可用，请稍后重试")
            }
            ConnectError::FingerprintMismatch => Self::failure(
                "tls_fingerprint_mismatch",
                "对端证书与服务端目录不一致，已断开（可能是对方换了证书）",
            ),
            ConnectError::IdentityMismatch { expected, actual } => Self::failure(
                "identity_mismatch",
                format!("对端自称 {actual}，与目标 {expected} 不符"),
            ),
            ConnectError::Rejected(reason) => {
                Self::failure("rejected", format!("对端拒绝连接：{reason}"))
            }
            ConnectError::NotReady => Self::failure("not_logged_in", "尚未登录，无法建立直连"),
            ConnectError::Timeout(step, _) => Self::failure("timeout", format!("{step}超时")),
            ConnectError::Io(err) => Self::failure("network", format!("网络错误：{err}")),
            ConnectError::Protocol(err) => Self::failure("protocol", format!("协议错误：{err}")),
        }
    }
}

/// 发送一条文本（T3.5）。
///
/// 三条结果各自有含义：`delivered`（收到 ACK）、`queued`（对方不在线、已排队）、
/// `failed`（发出去了但没等到 ACK）。界面必须能区分——把三者都说成"已发送"，
/// 用户会以为对方看到了。
#[tauri::command]
pub async fn send_text(
    state: State<'_, AppState>,
    friend_id: String,
    content: String,
    msg_id: Option<String>,
) -> Result<SendReply, String> {
    let friend_id = friend_id.trim().to_owned();
    if friend_id.is_empty() {
        return Ok(SendReply::failure("invalid_target", "目标用户不能为空"));
    }

    match state.hub.send_text(&friend_id, &content, msg_id).await {
        Ok(outcome) => Ok(SendReply::from_outcome(outcome)),
        Err(err) => Ok(SendReply::from_error(err)),
    }
}

/// 发送结果。
#[derive(Debug, Clone, Serialize)]
pub struct SendReply {
    /// 是否已交给网络或队列（`failed` 也算 false）。
    pub ok: bool,

    /// 稳定错误码。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,

    /// 面向用户的说明。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,

    /// 消息 id，前端用它更新气泡状态。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msg_id: Option<String>,

    /// `delivered` / `queued` / `failed`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

impl SendReply {
    fn from_outcome(outcome: crate::net::session::SendOutcome) -> Self {
        use crate::net::session::SendOutcome;

        match outcome {
            SendOutcome::Delivered { msg_id } => Self {
                ok: true,
                code: None,
                message: None,
                msg_id: Some(msg_id),
                status: Some("delivered".to_owned()),
            },
            SendOutcome::Queued { msg_id } => Self {
                ok: true,
                code: Some("queued"),
                message: Some("对方不在线，消息已排队，上线后自动送达".to_owned()),
                msg_id: Some(msg_id),
                status: Some("queued".to_owned()),
            },
            SendOutcome::Failed { msg_id, reason } => Self {
                ok: false,
                code: Some("not_delivered"),
                message: Some(match reason {
                    "ack_timeout" => "对方未确认收到（超时）".to_owned(),
                    _ => "连接已断开，消息未发出".to_owned(),
                }),
                msg_id: Some(msg_id),
                status: Some("failed".to_owned()),
            },
        }
    }

    fn from_error(err: crate::net::session::SendError) -> Self {
        use crate::net::session::SendError;

        let (code, message) = match err {
            SendError::NotLoggedIn => ("not_logged_in", "尚未登录，无法发送".to_owned()),
            SendError::Empty => ("empty", "消息不能为空".to_owned()),
            SendError::TooLong { len, max } => {
                ("too_long", format!("消息过长（{len} 字符，上限 {max}）"))
            }
            SendError::QueueFull { max } => (
                "queue_full",
                format!("离线待发已满（上限 {max} 条），请等待对方上线"),
            ),
            SendError::Storage(detail) => ("storage", format!("本地库不可用：{detail}")),
        };

        Self {
            ok: false,
            code: Some(code),
            message: Some(message),
            msg_id: None,
            status: None,
        }
    }

    fn failure(code: &'static str, message: &str) -> Self {
        Self {
            ok: false,
            code: Some(code),
            message: Some(message.to_owned()),
            msg_id: None,
            status: None,
        }
    }
}

/// 拉历史消息（T3.6）。`before` 是向上翻页的游标（毫秒时间戳，严格小于）。
#[tauri::command]
pub async fn history(
    state: State<'_, AppState>,
    friend_id: String,
    before: Option<i64>,
    limit: Option<i64>,
) -> Result<HistoryReply, String> {
    let Some(store) = state.local_store().await else {
        return Ok(HistoryReply {
            ok: false,
            code: Some("storage_unavailable"),
            message: Some("本地库不可用，历史消息暂时无法显示".to_owned()),
            items: Vec::new(),
        });
    };

    let Some(owner) = state.hub.owner_id().await else {
        return Ok(HistoryReply {
            ok: false,
            code: Some("not_logged_in"),
            message: Some("尚未登录".to_owned()),
            items: Vec::new(),
        });
    };

    // 上限 200：一次翻太多会让界面卡住，而用户很少真需要一次看几百条。
    let limit = limit.unwrap_or(50).clamp(1, 200);

    match store.history(&owner, friend_id.trim(), before, limit).await {
        Ok(items) => Ok(HistoryReply {
            ok: true,
            code: None,
            message: None,
            items,
        }),
        Err(err) => Ok(HistoryReply {
            ok: false,
            code: Some("storage_error"),
            message: Some(err.to_string()),
            items: Vec::new(),
        }),
    }
}

/// 历史消息应答。
#[derive(Debug, Clone, Serialize)]
pub struct HistoryReply {
    /// 是否成功。
    pub ok: bool,

    /// 稳定错误码。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,

    /// 面向用户的说明。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,

    /// 按时间升序的消息。
    pub items: Vec<StoredMessage>,
}

/// 会话列表（T3.6）。
#[tauri::command]
pub async fn conversations(state: State<'_, AppState>) -> Result<ConversationsReply, String> {
    let Some(store) = state.local_store().await else {
        return Ok(ConversationsReply {
            ok: false,
            code: Some("storage_unavailable"),
            items: Vec::new(),
        });
    };

    let Some(owner) = state.hub.owner_id().await else {
        return Ok(ConversationsReply {
            ok: false,
            code: Some("not_logged_in"),
            items: Vec::new(),
        });
    };

    match store.list_conversations(&owner).await {
        Ok(items) => Ok(ConversationsReply {
            ok: true,
            code: None,
            items,
        }),
        Err(err) => {
            eprintln!("[peerline] 会话列表读取失败：{err}");
            Ok(ConversationsReply {
                ok: false,
                code: Some("storage_error"),
                items: Vec::new(),
            })
        }
    }
}

/// 会话列表应答。
#[derive(Debug, Clone, Serialize)]
pub struct ConversationsReply {
    /// 是否成功。
    pub ok: bool,

    /// 稳定错误码。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,

    /// 按最后消息时间倒序。
    pub items: Vec<ConversationSummary>,
}

/// 进入会话时清未读（T3.6）。
#[tauri::command]
pub async fn mark_read(state: State<'_, AppState>, friend_id: String) -> Result<(), String> {
    let Some(store) = state.local_store().await else {
        return Ok(());
    };
    let Some(owner) = state.hub.owner_id().await else {
        return Ok(());
    };

    store
        .clear_unread(&owner, friend_id.trim())
        .await
        .map_err(|err| err.to_string())
}

/// 当前待发条数（T3.7）。界面用它显示"等待对方上线（N 条）"。
#[tauri::command]
pub async fn queued_count(state: State<'_, AppState>) -> Result<u64, String> {
    let Some(store) = state.local_store().await else {
        return Ok(0);
    };
    let Some(owner) = state.hub.owner_id().await else {
        return Ok(0);
    };

    store
        .queued_count(&owner)
        .await
        .map_err(|err| err.to_string())
}
