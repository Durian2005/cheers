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
use crate::net::ctrl_session::{ConnState, CtrlDirectory, CtrlSession, Expect, RequestError};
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

/// 本地库重试连接的最小间隔。
///
/// 库真不在时每次读写都要白等一次 2 秒超时，10 秒的间隔足以在"库起来了"与
/// "别把界面拖成幻灯片"之间取平衡：最坏情况用户等 10 秒看到历史，而不是一直看不到。
const STORE_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);

/// 已登录账号的身份快照——就是 `auth:login_result` 载荷里那几个字段。
///
/// 为什么要留副本：那条事件**只发一次**。前端一刷新（右键「刷新」、F5、
/// WebView2 崩溃后自恢复）就再也拿不到它，而会话、凭据、P2P 都还在 Rust 侧跑着。
/// 详见 [`SessionMirror`]。
#[derive(Debug, Clone)]
pub struct SelfIdentity {
    pub user_id: String,
    /// 账号编号（`202600001`）。老服务端不下发时为 `None`，界面显示"未同步"。
    pub username: Option<String>,
    pub nickname: String,
    pub avatar: Option<String>,
    pub signature: Option<String>,
}

/// 界面可恢复状态：身份 + 连接态 + 最近一次往返。
///
/// **刷新 WebView 不等于登出。** 会话、凭据、好友缓存、本地库全在 Rust 侧常驻，
/// 前端只是一层视图；重载只清掉 Pinia 里的副本。没有这份镜像，界面按初始值渲染
/// 就成了登录页——用户看到的是"我明明登着，怎么突然被踢出来了"，而实际上
/// 密码都没重新输过，服务端那边也一直是同一条连接。
///
/// 恢复由 [`crate::auth::auth_resume`] 把 `auth:login_result` 按原样重放完成，
/// 不另写一套"恢复时该加载什么"：各 store 收到的与真实登录完全相同。
///
/// 只在内存里：进程退出即失效，与"登录态不落盘"保持一致（凭据只活在会话任务里）。
#[derive(Debug, Clone, Default)]
pub struct SessionMirror {
    /// 当前登录的账号；`None` 表示未登录或会话已终态结束。
    pub me: Option<SelfIdentity>,
    /// 最近一次对外广播的连接态，恢复时原样重放给状态栏。
    pub state: ConnState,
    /// 最近一次登录往返毫秒数；未连上时为 `None`。
    pub rtt_ms: Option<u64>,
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
    /// 本地库重连的串行闸门：多个命令同时发现"库不可用"时，只让一个去连。
    pub(crate) store_gate: tokio::sync::Mutex<()>,
    /// 上次尝试连库的时刻，用于限频（见 [`AppState::local_store`]）。
    pub(crate) store_retry_at: Mutex<Option<std::time::Instant>>,
    /// P2P 会话中心：连接池、发送、ACK、补发都在这儿。
    pub(crate) hub: P2pHub,
    /// 消息事件的接收端，第一次登录时交给转发任务（只需交接一次）。
    pub(crate) msg_rx: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<MsgEvent>>>,
    /// 界面可恢复状态：WebView 重载后靠它把登录态接回来（见 [`SessionMirror`]）。
    /// `std::sync::Mutex` 足够：只在事件转发里写、在 `auth_resume` 里读，都是瞬时操作。
    pub(crate) mirror: Arc<Mutex<SessionMirror>>,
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
            store_gate: tokio::sync::Mutex::new(()),
            store_retry_at: Mutex::new(None),
            hub: P2pHub::new(owner, store, msg_tx),
            msg_rx: Mutex::new(Some(msg_rx)),
            mirror: Arc::new(Mutex::new(SessionMirror::default())),
        }
    }

    /// 本地库读句柄；不可用时会**限频**地重试连接一次。
    ///
    /// 为什么要重试：登录那一刻 Mongo 还没起来（服务刚启动、或者库崩过），`store`
    /// 就会一直是 `None`，会话列表与历史从此打不开，直到用户重新登录——而界面上
    /// 只会显示「还没有会话」，看起来就是聊天记录全丢了。重试把「库恢复后历史
    /// 自己回来」变成默认行为。
    ///
    /// 限频见 [`STORE_RETRY_INTERVAL`]：`LocalStore::connect` 自带 2 秒超时，
    /// 库一直不在时每个命令都去试一次会把界面拖成幻灯片。
    pub(crate) async fn local_store(&self) -> Option<LocalStore> {
        if let Some(store) = self.store.read().await.clone() {
            return Some(store);
        }

        {
            let last = self.store_retry_at.lock().expect("本地库重试时刻锁中毒");
            if let Some(at) = *last {
                if at.elapsed() < STORE_RETRY_INTERVAL {
                    return None;
                }
            }
        }

        // 串行化：多个命令同时进来时，只让一个真的去连，其余等它出结果。
        let _gate = self.store_gate.lock().await;
        if let Some(store) = self.store.read().await.clone() {
            return Some(store);
        }

        *self.store_retry_at.lock().expect("本地库重试时刻锁中毒") =
            Some(std::time::Instant::now());

        match LocalStore::connect(&crate::config::mongo_uri(), &crate::config::db_name()).await {
            Ok(store) => {
                if let Err(err) = store.ensure_indexes().await {
                    // 索引建不出来不致命（功能会退化成"可能重复"），但必须留痕。
                    eprintln!("[cheers] 本地库索引创建失败：{err}");
                }
                *self.store.write().await = Some(store.clone());
                eprintln!("[cheers] 本地库已连接（重试成功）");
                Some(store)
            }
            Err(err) => {
                eprintln!("[cheers] 本地库仍不可用：{err}");
                None
            }
        }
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
pub(crate) fn session_handle(state: &AppState) -> Result<CtrlSession, String> {
    let slot = state.session.lock().expect("会话槽位锁中毒");
    slot.as_ref()
        .cloned()
        .ok_or_else(|| "尚未登录，无法执行好友操作".to_owned())
}

/// 把 `request()` 的三种失败映射成用户能看懂的话。
///
/// 超时的文案不写「网络慢」：超时发生时服务端侧已经把连接断开重建，
/// 用户重试一次就会走新连接，说「请重试」比说「网络慢」更接近真相。
pub(crate) fn request_error_message(err: RequestError) -> String {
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
/// 双端同时发起不再算失败：两条连接都会建起来，由 `P2pHub::attach` 按 id 定序收敛成一条。
/// 以前这里要"等对端那条进池"，是因为发起方会凭 id 大小自弃；自弃一旦发生而对方
/// 根本没发起，就再也没人建连了。
pub async fn ensure_link(
    session: &Arc<Mutex<Option<CtrlSession>>>,
    profile: &Arc<tokio::sync::RwLock<Option<SelfProfile>>>,
    hub: &P2pHub,
    friend_id: &str,
) -> Result<crate::net::p2p::Role, LinkError> {
    let Some(local) = profile.read().await.clone() else {
        return Err(LinkError::NotReady);
    };

    let identity = Identity::load_or_create(crate::config::identity_dir())
        .map_err(|err| LinkError::Identity(err.to_string()))?;

    let directory = CtrlDirectory::new(Arc::clone(session));

    match connect_peer(&directory, &identity, &local, friend_id).await {
        Ok(link) => {
            let role = link.role();
            // 交给会话中心：去重、拆读写、起读循环、顺手补发离线队列。
            hub.attach(link).await;
            Ok(role)
        }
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
        Ok(role) => Ok(P2pReply::ready(role)),

        Err(LinkError::NotReady) => {
            Ok(P2pReply::failure("not_logged_in", "尚未登录，无法建立直连"))
        }
        Err(LinkError::Identity(detail)) => Ok(P2pReply::failure("identity_unavailable", detail)),
        Err(LinkError::Connect(err)) => Ok(P2pReply::from_error(err)),
    }
}

/// 发消息/文件前确保直连可用，**只给不能排队的发送用**（闪照、文件）。
///
/// 普通文本不该走这里：它离线时进队列由上线补发，多一次建连尝试只会让"对方不在线"
/// 的发送变慢。而闪照按 FR-B11 不进队列、文件本来就不排队，连不上就是发不出去。
///
/// 返回 `Err((code, message))` 的 code 与 `SendReply` / `FileSendReply` 的码表同一口径。
async fn ensure_link_for_required_send(
    state: &AppState,
    friend_id: &str,
) -> Result<(), (Option<&'static str>, String)> {
    if state.hub.is_online(friend_id).await {
        return Ok(());
    }

    match ensure_link(&state.session, &state.profile, &state.hub, friend_id).await {
        // 连接已在池里（双端撞车时 `attach` 会收敛成一条），可以直接发。
        Ok(_) => Ok(()),
        Err(LinkError::NotReady) => Err((Some("not_logged_in"), "尚未登录，无法发送".to_owned())),
        Err(LinkError::Identity(detail)) => Err((Some("identity_unavailable"), detail)),
        Err(LinkError::Connect(err)) => {
            // 复用建连那套分类：对方不在线、证书指纹不符、身份不符各有各的话。
            let reply = P2pReply::from_error(err);
            Err((
                reply.code,
                reply.message.unwrap_or_else(|| "无法建立直连".to_owned()),
            ))
        }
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
    burn: Option<bool>,
) -> Result<SendReply, String> {
    let friend_id = friend_id.trim().to_owned();
    if friend_id.is_empty() {
        return Ok(SendReply::failure("invalid_target", "目标用户不能为空"));
    }

    // 闪照不进离线队列（FR-B11），必须真的连上才发得出去。以前这里直接依赖
    // `hub.send_text` 判断在线，双端同时发起被判负的那一瞬间就会返回
    // 「闪照需要对方在线」—— 两边明明都在线。这里先确保直连。
    if burn.unwrap_or(false) {
        if let Err((code, message)) = ensure_link_for_required_send(state.inner(), &friend_id).await
        {
            return Ok(SendReply {
                ok: false,
                code,
                message: Some(message),
                msg_id: None,
                status: Some("failed".to_owned()),
            });
        }
    }

    match state
        .hub
        .send_text(&friend_id, &content, msg_id, burn.unwrap_or(false))
        .await
    {
        Ok(outcome) => Ok(SendReply::from_outcome(outcome)),
        Err(err) => Ok(SendReply::from_error(err)),
    }
}

/// 告诉对端"我正在输入"（protocol §4.4）。
///
/// 返回是否真的发出去了。**界面不该为 `false` 弹提示**：输入提示是可丢的提示性帧，
/// 对方不在线时少一行小字，比弹一个"输入提示发送失败"合理得多。
///
/// 节流在 `stores/chat.ts` 做：这里每调一次就一帧，调用频率由界面决定。
#[tauri::command]
pub async fn send_typing(
    state: State<'_, AppState>,
    friend_id: String,
    is_typing: bool,
) -> Result<bool, String> {
    let friend_id = friend_id.trim();
    if friend_id.is_empty() {
        return Ok(false);
    }

    Ok(state.hub.set_typing(friend_id, is_typing).await)
}

/// 回一条已读回执（protocol §4.5）。
///
/// 返回是否真的发出去了。**界面不该为 `false` 弹提示**：对端离线或连接刚断时
/// 这条可丢的回执没必要打扰用户，下次会话可见时再发即可。
#[tauri::command]
pub async fn send_read_receipt(
    state: State<'_, AppState>,
    friend_id: String,
    msg_id: String,
) -> Result<bool, String> {
    let friend_id = friend_id.trim();
    let msg_id = msg_id.trim();
    if friend_id.is_empty() || msg_id.is_empty() {
        return Ok(false);
    }

    Ok(state.hub.send_read(friend_id, msg_id).await)
}

/// 发送结果。
///
/// `rename_all` 不是风格问题：前端读的是 `msgId`，漏掉它这里就会静默变成
/// `undefined`——不报错、不提示，只是"卡片的 key 是 undefined"这种怪现象。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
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
                message: Some("对方暂不可达，消息已排队，恢复直连后自动送达".to_owned()),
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
            // 闪照不能排队：界面据此把开关禁掉并提示"需要对方在线"。
            SendError::BurnRequiresOnline => {
                ("burn_requires_online", "闪照需要对方在线".to_owned())
            }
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

/// 删除类命令的统一返回。
///
/// 不用 `Result<(), String>`：界面要区分"删掉了 N 条"和"本来就没有"，
/// 而 `Err(String)` 又会被当成异常弹在控制台里。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteReply {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// 受影响的会话（对方 userId）；只有删单条会带回它，前端据此刷新那一个会话。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conv_id: Option<String>,
    /// 删除条数：单条恒为 1，会话级与清空是实际条数。
    pub deleted: u64,
}

impl DeleteReply {
    fn failure(code: &str, message: &str) -> Self {
        Self {
            ok: false,
            code: Some(code.to_owned()),
            message: Some(message.to_owned()),
            conv_id: None,
            deleted: 0,
        }
    }
}

/// 删除一条消息（**仅本机副本**，对方设备上的记录不受影响）。
#[tauri::command]
pub async fn delete_message(
    state: State<'_, AppState>,
    msg_id: String,
) -> Result<DeleteReply, String> {
    let Some(store) = state.local_store().await else {
        return Ok(DeleteReply::failure(
            "storage_unavailable",
            "本地库不可用，暂时无法删除",
        ));
    };
    let Some(owner) = state.hub.owner_id().await else {
        return Ok(DeleteReply::failure("not_logged_in", "尚未登录"));
    };

    match store.delete_message(&owner, msg_id.trim()).await {
        Ok(Some(conv_id)) => Ok(DeleteReply {
            ok: true,
            code: None,
            message: None,
            conv_id: Some(conv_id),
            deleted: 1,
        }),
        // 已经删过 / 从来不存在：对用户是同一件事，不必区分。
        Ok(None) => Ok(DeleteReply::failure("not_found", "这条消息已经不在了")),
        Err(err) => Ok(DeleteReply::failure(
            "storage_error",
            &format!("删除失败：{err}"),
        )),
    }
}

/// 删除整个会话（**仅本机副本**）：消息与会话摘要一起清掉。
#[tauri::command]
pub async fn delete_conversation(
    state: State<'_, AppState>,
    friend_id: String,
) -> Result<DeleteReply, String> {
    let Some(store) = state.local_store().await else {
        return Ok(DeleteReply::failure(
            "storage_unavailable",
            "本地库不可用，暂时无法删除",
        ));
    };
    let Some(owner) = state.hub.owner_id().await else {
        return Ok(DeleteReply::failure("not_logged_in", "尚未登录"));
    };

    match store.delete_conversation(&owner, friend_id.trim()).await {
        Ok(deleted) => Ok(DeleteReply {
            ok: true,
            code: None,
            message: None,
            conv_id: Some(friend_id),
            deleted,
        }),
        Err(err) => Ok(DeleteReply::failure(
            "storage_error",
            &format!("删除失败：{err}"),
        )),
    }
}

/// 清空本机全部聊天记录（消息 + 会话摘要）。好友、账号、设置与磁盘文件都不动。
#[tauri::command]
pub async fn clear_all_messages(state: State<'_, AppState>) -> Result<DeleteReply, String> {
    let Some(store) = state.local_store().await else {
        return Ok(DeleteReply::failure(
            "storage_unavailable",
            "本地库不可用，暂时无法清空",
        ));
    };
    let Some(owner) = state.hub.owner_id().await else {
        return Ok(DeleteReply::failure("not_logged_in", "尚未登录"));
    };

    match store.clear_all_messages(&owner).await {
        Ok(deleted) => Ok(DeleteReply {
            ok: true,
            code: None,
            message: None,
            conv_id: None,
            deleted,
        }),
        Err(err) => Ok(DeleteReply::failure(
            "storage_error",
            &format!("清空失败：{err}"),
        )),
    }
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
            eprintln!("[cheers] 会话列表读取失败：{err}");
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

// ---------------------------------------------------------------------------
// 文件域（T4.2–T4.4）。返回结构与 `SendReply` 同一套口径：`ok` + 稳定 `code`，
// 界面按码选文案，不解析 error 字符串。
// ---------------------------------------------------------------------------

/// 发送文件的返回。传输本身在后台任务里跑，这里只回"已受理"。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSendReply {
    /// 是否受理（文件存在、大小合规、对方在线）。
    pub ok: bool,

    /// 稳定错误码：`not_logged_in` / `peer_offline` / `not_found` /
    /// `too_large` / `invalid_name` / `io_error` / `storage` / `connection_lost`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,

    /// 面向用户的说明。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,

    /// 消息 id（气泡 identity，与 `file:state` 事件的 `msgId` 对上）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msg_id: Option<String>,

    /// 块归属键（取消命令的参数）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<u32>,

    /// 总字节数。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,

    /// `file` / `image`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msg_type: Option<String>,
}

/// 发送一个文件（FR-FL1）。
///
/// 超过 200 MB 在这里就拒（FR-FL7），不产生任何网络请求；受理后传输在后台跑，
/// 进度与状态变化经 `file:progress` / `file:state` 事件推给界面。
#[tauri::command]
pub async fn send_file(
    state: State<'_, AppState>,
    friend_id: String,
    path: String,
    burn: Option<bool>,
) -> Result<FileSendReply, String> {
    let friend_id = friend_id.trim().to_owned();
    if friend_id.is_empty() {
        return Ok(FileSendReply {
            ok: false,
            code: Some("invalid_target"),
            message: Some("目标用户不能为空".to_owned()),
            msg_id: None,
            file_id: None,
            total: None,
            msg_type: None,
        });
    }

    // 文件不排队（大文件与文件闪照都要求对方在线），先确保直连；
    // 否则双连去重的那一瞬间会告诉用户「对方不在线」，而两边都在线。
    if let Err((code, message)) = ensure_link_for_required_send(state.inner(), &friend_id).await {
        return Ok(FileSendReply {
            ok: false,
            code,
            message: Some(message),
            msg_id: None,
            file_id: None,
            total: None,
            msg_type: None,
        });
    }

    match state
        .hub
        .send_file(&friend_id, path.trim(), burn.unwrap_or(false))
        .await
    {
        Ok(start) => Ok(FileSendReply {
            ok: true,
            code: None,
            message: None,
            msg_id: Some(start.msg_id),
            file_id: Some(start.file_id),
            total: Some(start.total),
            msg_type: Some(start.msg_type),
        }),
        Err(err) => {
            use crate::net::session::SendFileError;
            let (code, message) = match &err {
                SendFileError::NotLoggedIn => ("not_logged_in", "尚未登录，无法发送文件"),
                SendFileError::PeerOffline => ("peer_offline", "对方不在线，无法发送文件"),
                SendFileError::NotFound => ("not_found", "文件不存在或无法读取"),
                SendFileError::TooLarge { size, max } => {
                    return Ok(FileSendReply {
                        ok: false,
                        code: Some("too_large"),
                        message: Some(format!(
                            "文件过大（{:.1} MB，上限 {:.0} MB）",
                            *size as f64 / 1024.0 / 1024.0,
                            *max as f64 / 1024.0 / 1024.0
                        )),
                        msg_id: None,
                        file_id: None,
                        total: None,
                        msg_type: None,
                    });
                }
                SendFileError::InvalidName => ("invalid_name", "文件名无效"),
                SendFileError::Io(detail) => {
                    return Ok(FileSendReply {
                        ok: false,
                        code: Some("io_error"),
                        message: Some(format!("读取文件失败：{detail}")),
                        msg_id: None,
                        file_id: None,
                        total: None,
                        msg_type: None,
                    });
                }
                SendFileError::Storage(detail) => {
                    return Ok(FileSendReply {
                        ok: false,
                        code: Some("storage"),
                        message: Some(format!("本地库不可用：{detail}")),
                        msg_id: None,
                        file_id: None,
                        total: None,
                        msg_type: None,
                    });
                }
                SendFileError::ConnectionLost => ("connection_lost", "连接已断开，文件未发出"),
            };

            Ok(FileSendReply {
                ok: false,
                code: Some(code),
                message: Some(message.to_owned()),
                msg_id: None,
                file_id: None,
                total: None,
                msg_type: None,
            })
        }
    }
}

/// 布尔操作的统一返回（接收 / 拒绝 / 取消文件）。
#[derive(Debug, Clone, Serialize)]
pub struct FileOpReply {
    /// 是否找到在途传输并已受理。
    pub ok: bool,

    /// 失败说明；成功时为 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// 同意接收一个文件（FR-FL2）。
#[tauri::command]
pub async fn accept_file(
    state: State<'_, AppState>,
    friend_id: String,
    file_id: u32,
) -> Result<FileOpReply, String> {
    match state.hub.accept_file(friend_id.trim(), file_id).await {
        Ok(()) => Ok(FileOpReply {
            ok: true,
            message: None,
        }),
        Err(message) => Ok(FileOpReply {
            ok: false,
            message: Some(message),
        }),
    }
}

/// 拒绝接收一个文件（FR-FL2）。发送方会看到"对方已拒绝"。
#[tauri::command]
pub async fn reject_file(
    state: State<'_, AppState>,
    friend_id: String,
    file_id: u32,
) -> Result<FileOpReply, String> {
    match state
        .hub
        .reject_file(friend_id.trim(), file_id, "对方拒绝接收")
        .await
    {
        Ok(()) => Ok(FileOpReply {
            ok: true,
            message: None,
        }),
        Err(message) => Ok(FileOpReply {
            ok: false,
            message: Some(message),
        }),
    }
}

/// 取消一条传输（FR-FL4）。双方都可以点；临时文件由各自清理。
#[tauri::command]
pub async fn cancel_file(
    state: State<'_, AppState>,
    friend_id: String,
    file_id: u32,
) -> Result<FileOpReply, String> {
    let found = state.hub.cancel_file(friend_id.trim(), file_id).await;
    Ok(FileOpReply {
        ok: found,
        message: found.then(|| "已请求取消".to_owned()),
    })
}

/// 用系统默认方式打开一个路径（FR-FL5、FR-FL6）。
///
/// `reveal = true` 时在资源管理器里**定位**文件（打开文件夹并选中）；
/// `false` 时直接打开（图片点开看大图用系统看图工具，不内置查看器）。
/// 路径不存在时返回 `ok:false`，不静默——"点了没反应"最让用户困惑。
#[tauri::command]
pub async fn open_path(path: String, reveal: bool) -> Result<FileOpReply, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Ok(FileOpReply {
            ok: false,
            message: Some("路径为空".to_owned()),
        });
    }
    if !std::path::Path::new(trimmed).exists() {
        return Ok(FileOpReply {
            ok: false,
            message: Some("文件已不在原位置".to_owned()),
        });
    }

    let target = if reveal {
        format!("/select,{trimmed}")
    } else {
        trimmed.to_owned()
    };

    // explorer 的返回码没有意义（它经常"成功"地返回 1），不判码，只看是否启动成功。
    match std::process::Command::new("explorer").arg(&target).spawn() {
        Ok(_) => Ok(FileOpReply {
            ok: true,
            message: None,
        }),
        Err(err) => Ok(FileOpReply {
            ok: false,
            message: Some(format!("无法打开：{err}")),
        }),
    }
}

/// 图片内联预览的返回。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImagePreviewReply {
    /// 是否成功读出。
    pub ok: bool,

    /// 失败码：`too_large`（超过内联上限，降级为文件卡片）/ `not_found` / `io_error`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,

    /// `data:image/png;base64,…` 形态的地址，直接给 `<img :src>`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_url: Option<String>,

    /// 文件字节数。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// 内联预览的大小上限。给 WebView 塞 20 MB 的 base64 是把内存问题
/// 伪装成界面问题——超限就降级为文件卡片。
const PREVIEW_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// 读取一张图片做内联预览（FR-FL6）。
///
/// 经 Rust 读文件转 base64 `data:` URL，而不是用资产协议直接指向磁盘路径：
/// 后者会把**任意路径**暴露成可被 WebView 请求的资源，而这里只放行
/// 明确是图片、明确小于上限的单个文件。
#[tauri::command]
pub async fn read_image_preview(path: String) -> Result<ImagePreviewReply, String> {
    let trimmed = path.trim().to_owned();
    let meta = match tokio::fs::metadata(&trimmed).await {
        Ok(meta) => meta,
        Err(_) => {
            return Ok(ImagePreviewReply {
                ok: false,
                code: Some("not_found"),
                data_url: None,
                size: None,
            });
        }
    };

    let size = meta.len();
    if size > PREVIEW_MAX_BYTES {
        return Ok(ImagePreviewReply {
            ok: false,
            code: Some("too_large"),
            data_url: None,
            size: Some(size),
        });
    }

    let ext = std::path::Path::new(&trimmed)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        // 非图片扩展名不读：这不是预览的活。
        _ => {
            return Ok(ImagePreviewReply {
                ok: false,
                code: Some("not_found"),
                data_url: None,
                size: Some(size),
            });
        }
    };

    match tokio::fs::read(&trimmed).await {
        Ok(bytes) => {
            use base64::Engine as _;
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            Ok(ImagePreviewReply {
                ok: true,
                code: None,
                data_url: Some(format!("data:{mime};base64,{encoded}")),
                size: Some(size),
            })
        }
        Err(_) => Ok(ImagePreviewReply {
            ok: false,
            code: Some("io_error"),
            data_url: None,
            size: Some(size),
        }),
    }
}

// ---------------------------------------------------------------------------
// 账号资料与设置（T4.5 / T4.6）。
// 与前面的命令同一套口径：`ok` + 稳定 `code` + 面向用户的 `message`，
// 界面按码选文案，不解析错误字符串。
// ---------------------------------------------------------------------------

/// 设置读写的统一返回。
///
/// **总是带回一份完整设置**：失败时是当前库里的值（或库不可用时的缺省值），
/// 前端据此回滚界面，不必自己保存"改动前是什么"。
#[derive(Debug, Clone, Serialize)]
pub struct SettingsReply {
    /// 是否成功（读失败 / 写失败都是 `false`）。
    pub ok: bool,

    /// 稳定错误码：`not_logged_in` / `storage_unavailable` / `storage_error` /
    /// `invalid_value` / `empty_patch`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,

    /// `invalid_value` 时指出是哪一项（线上字段名，如 `fontSize`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<&'static str>,

    /// 面向用户的说明。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,

    /// 完整设置。前端拿到就应用，不自己补默认值（决策 D10）。
    pub settings: crate::store::settings::Settings,
}

impl SettingsReply {
    /// 成功：带回落库后的完整值。
    fn ok(settings: crate::store::settings::Settings) -> Self {
        Self {
            ok: true,
            code: None,
            field: None,
            message: None,
            settings,
        }
    }

    /// 失败：带回可用的值 + 结构化原因。
    fn fail(
        code: &'static str,
        message: impl Into<String>,
        settings: crate::store::settings::Settings,
    ) -> Self {
        Self {
            ok: false,
            code: Some(code),
            field: None,
            message: Some(message.into()),
            settings,
        }
    }
}

/// 读本机设置（T4.5）。登录后由 `stores/settings.ts` 调一次。
///
/// 未登录时返回缺省值并带 `not_logged_in`：界面此时还在登录页，
/// 但主题与字号必须已经能应用（默认深色 13px 就是缺省值本身）。
#[tauri::command]
pub async fn settings_get(state: State<'_, AppState>) -> Result<SettingsReply, String> {
    let Some(owner) = state.hub.owner_id().await else {
        return Ok(SettingsReply::fail(
            "not_logged_in",
            "尚未登录，显示默认设置",
            crate::store::settings::Settings::default(),
        ));
    };

    let Some(store) = state.local_store().await else {
        return Ok(SettingsReply::fail(
            "storage_unavailable",
            "本地库不可用，设置无法保存",
            crate::store::settings::Settings::default(),
        ));
    };

    match store.load_settings(&owner).await {
        Ok(settings) => Ok(SettingsReply::ok(settings)),
        Err(err) => {
            eprintln!("[cheers] 设置读取失败：{err}");
            Ok(SettingsReply::fail(
                "storage_error",
                "设置读取失败，暂时使用默认值",
                crate::store::settings::Settings::default(),
            ))
        }
    }
}

/// 写设置（T4.5）。改动即写，没有"保存"按钮。
///
/// 顺序是**先校验、再写库、最后广播**：
/// - 校验放在写库前，非法值不落盘（否则下次启动界面会崩在字号计算上）；
/// - 写库成功才发 `settings:changed`，多窗口才不会"一个窗口改了、另一个显示改了但库里没改"。
#[tauri::command]
pub async fn settings_set(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    patch: crate::store::settings::SettingsPatch,
) -> Result<SettingsReply, String> {
    use tauri::Emitter as _;

    let Some(owner) = state.hub.owner_id().await else {
        return Ok(SettingsReply::fail(
            "not_logged_in",
            "尚未登录，无法修改设置",
            crate::store::settings::Settings::default(),
        ));
    };

    let Some(store) = state.local_store().await else {
        return Ok(SettingsReply::fail(
            "storage_unavailable",
            "本地库不可用，设置无法保存",
            crate::store::settings::Settings::default(),
        ));
    };

    if patch.is_empty() {
        // 空补丁是调用方的 bug（界面在"无改动"时应禁用控件），
        // 但不必报成错误：读一次当前值原样返回，界面自然复位。
        let current = store
            .load_settings(&owner)
            .await
            .unwrap_or_else(|_| crate::store::settings::Settings::default());
        return Ok(SettingsReply::fail(
            "empty_patch",
            "没有需要修改的项",
            current,
        ));
    }

    // 基准值取库里的当前值：部分更新必须叠加在真实状态上，
    // 而不是叠加在前端以为的状态上（那是并发覆盖的经典来源）。
    let base = match store.load_settings(&owner).await {
        Ok(settings) => settings,
        Err(err) => {
            eprintln!("[cheers] 设置基准值读取失败：{err}");
            crate::store::settings::Settings::default()
        }
    };

    let next = match patch.apply_to(&base) {
        Ok(next) => next,
        Err(err) => {
            return Ok(SettingsReply {
                ok: false,
                code: Some("invalid_value"),
                field: Some(err.field),
                message: Some(err.message.to_owned()),
                settings: base,
            });
        }
    };

    if let Err(err) = store.save_settings(&owner, &next).await {
        eprintln!("[cheers] 设置写入失败：{err}");
        return Ok(SettingsReply::fail("storage_error", "设置保存失败", base));
    }

    // 广播给所有窗口（含发起方）。发起方也走同一条路径应用，
    // 这样"本窗口改的"和"另一个窗口改的"在界面上是同一条代码路径，不会分叉。
    if let Err(err) = app.emit("settings:changed", serde_json::json!({ "settings": next })) {
        eprintln!("[cheers] 设置变更广播失败：{err}");
    }

    Ok(SettingsReply::ok(next))
}

/// 资料更新命令的返回。
#[derive(Debug, Clone, Serialize)]
pub struct ProfileUpdateReply {
    /// 服务端是否接受（本地校验不通过时也是 `false`）。
    pub ok: bool,

    /// 失败原因：本地校验是 `invalid_nickname` / `invalid_signature` / `invalid_avatar` /
    /// `empty_patch` / `not_logged_in`；服务端拒绝时是对应的协议错误码字符串（`"1007"` 等）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,

    /// 面向用户的说明。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,

    /// 落库后的完整资料（`PROFILE_UPDATED.user`）。成功时必有。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<peerline_protocol::msg::ProfileUser>,
}

impl ProfileUpdateReply {
    fn fail(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            code: Some(code.into()),
            message: Some(message.into()),
            user: None,
        }
    }
}

/// 内置头像 id：`a1`…`a12`。
const AVATAR_IDS: [&str; 12] = [
    "a1", "a2", "a3", "a4", "a5", "a6", "a7", "a8", "a9", "a10", "a11", "a12",
];

/// 自定义头像 data URI 的前缀白名单（protocol §3.3）。
///
/// **不含 `image/svg+xml`**：SVG 可以内嵌脚本，前端用 `<img src>` 渲染头像，
/// 放行等于给自己开一条存储型 XSS。服务端也挡了这一种，两边口径一致。
const AVATAR_DATA_PREFIXES: [&str; 3] = [
    "data:image/jpeg;base64,",
    "data:image/png;base64,",
    "data:image/webp;base64,",
];

/// 自定义头像整串长度上限（48 KB），与服务端 `MaxAvatarLength` 一致。
const MAX_AVATAR_LEN: usize = 48 * 1024;

/// 头像取值是否合法：内置编号，或长度合规、载荷为 base64 字母表的 data URI。
///
/// 口径必须与 `ProfileHandler.IsValidAvatar` 逐条对齐，**不能比服务端宽松**：
/// 本地放行而服务端拒绝，用户看到的就是「点了保存、过一会儿说格式不对」。
/// 反过来（本地更严）只是少一次往返，可以接受。
fn is_valid_avatar(value: &str) -> bool {
    if AVATAR_IDS.contains(&value) {
        return true;
    }

    if value.len() > MAX_AVATAR_LEN {
        return false;
    }

    let Some(payload) = AVATAR_DATA_PREFIXES
        .iter()
        .find_map(|prefix| value.strip_prefix(prefix))
    else {
        return false;
    };

    // padding 只允许出现在末尾且最多 2 个；中间的 '=' 会让服务端正则拒掉。
    let body = payload.trim_end_matches('=');
    let padding = payload.len() - body.len();
    if body.is_empty() || padding > 2 {
        return false;
    }

    body.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/')
}

/// 改个人资料（T4.6，FR-S1）。
///
/// 三项都可选（`None` = 不动），但**三项全空直接本地拒绝**：服务端会回 `1007`，
/// 在本地拦下能省一次往返，也让界面拿到统一的 `empty_patch` 语义。
///
/// 本地校验口径与协议 §3.3 一致：昵称 1–24 字符（按码点，不按字节）、
/// 签名 ≤ 60 字符、头像为内置 id 或 jpeg/png/webp 的 data URI。字符数按 `chars().count()` 数——
/// 用 `len()` 会把"张三"算成 6 个字符，用户看到「已超出」却只打了两个字。
#[tauri::command]
pub async fn profile_update(
    state: State<'_, AppState>,
    nickname: Option<String>,
    signature: Option<String>,
    avatar: Option<String>,
) -> Result<ProfileUpdateReply, String> {
    use peerline_protocol::msg::{ProfileUpdate, ProfileUpdated};

    let nickname = nickname.map(|value| value.trim().to_owned());
    let signature = signature.map(|value| value.trim().to_owned());
    let avatar = avatar.map(|value| value.trim().to_owned());

    if nickname.is_none() && signature.is_none() && avatar.is_none() {
        return Ok(ProfileUpdateReply::fail(
            "empty_patch",
            "没有需要修改的资料",
        ));
    }

    if let Some(value) = &nickname {
        let chars = value.chars().count();
        if !(1..=24).contains(&chars) {
            return Ok(ProfileUpdateReply::fail(
                "invalid_nickname",
                "昵称需为 1–24 个字符",
            ));
        }
    }

    if let Some(value) = &signature {
        if value.chars().count() > 60 {
            return Ok(ProfileUpdateReply::fail(
                "invalid_signature",
                "签名不能超过 60 个字符",
            ));
        }
    }

    if let Some(value) = &avatar {
        if !is_valid_avatar(value) {
            return Ok(ProfileUpdateReply::fail(
                "invalid_avatar",
                "头像格式不支持（内置头像，或 jpeg/png/webp 图片）",
            ));
        }
    }

    let session = match session_handle(&state) {
        Ok(session) => session,
        Err(message) => return Ok(ProfileUpdateReply::fail("not_logged_in", message)),
    };

    let request = ControlMsg::ProfileUpdate(ProfileUpdate {
        nickname,
        signature,
        avatar,
    });

    match session.request(request, Expect::ProfileUpdate).await {
        Ok(ControlMsg::ProfileUpdated(ProfileUpdated {
            ok,
            code,
            message,
            user,
        })) => {
            if !ok {
                return Ok(ProfileUpdateReply {
                    ok: false,
                    code: code.map(|value| value.to_string()),
                    message: message.or_else(|| Some("资料未能保存".to_owned())),
                    user: None,
                });
            }

            Ok(ProfileUpdateReply {
                ok: true,
                code: None,
                message: None,
                user,
            })
        }
        Ok(_) => Ok(ProfileUpdateReply::fail("protocol", "服务端应答类型不符")),
        Err(err) => Ok(ProfileUpdateReply::fail(
            "network",
            request_error_message(err),
        )),
    }
}

// ---------------------------------------------------------------------------
// 闪照（T4.7–T4.9）
// ---------------------------------------------------------------------------

/// 揭开一条文字闪照的结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevealTextReply {
    /// 是否拿到了明文。
    pub ok: bool,

    /// 稳定错误码：`not_burn` / `burned` / `missing_key` / `decrypt_failed` /
    /// `not_logged_in` / `storage`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,

    /// 面向用户的说明。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,

    /// 明文。**只经由这个返回值进入前端**，不落库、不进事件。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,

    /// 倒计时秒数（发送方算好下发的值）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reveal_sec: Option<u8>,
}

/// 揭开一条文字闪照（FR-B3）。
///
/// 明文只走返回值，**不进数据库、不进事件流**：事件会被前端日志、devtools 看到，
/// 而闪照的承诺是"看一次就没了"。
///
/// 已焚毁的返回 `code:"burned"` 而不是错误——界面据此显示"消息已销毁"，
/// 与"解密失败"（`decrypt_failed`）是两种完全不同的呈现。
#[tauri::command]
pub async fn reveal_burn_text(
    state: State<'_, AppState>,
    msg_id: String,
) -> Result<RevealTextReply, String> {
    let Some(owner) = state.hub.owner_id().await else {
        return Ok(RevealTextReply::fail("not_logged_in", "尚未登录"));
    };
    let Some(store) = state.local_store().await else {
        return Ok(RevealTextReply::fail("storage", "本地库不可用"));
    };

    let payload = match store.burn_payload(&owner, msg_id.trim()).await {
        Ok(Some(payload)) => payload,
        Ok(None) => return Ok(RevealTextReply::fail("not_burn", "这条消息不是闪照")),
        Err(err) => {
            eprintln!("[cheers] 读取闪照失败：{err}");
            return Ok(RevealTextReply::fail("storage", "读取闪照失败"));
        }
    };

    if payload.burned_at.is_some() {
        return Ok(RevealTextReply::fail("burned", "消息已销毁"));
    }

    let Some(enc) = payload.enc else {
        // 焚毁流程把 enc 清掉了但 burnedAt 没写上：库本身坏了，按解密失败处理。
        return Ok(RevealTextReply::fail("missing_key", "闪照已损坏"));
    };

    let Some(cipher) = enc.cipher.as_ref() else {
        // 图片闪照走 `reveal_burn_image`；这里拿到的是没有密文的记录。
        return Ok(RevealTextReply::fail("not_burn", "这条消息不是文字闪照"));
    };

    let key = crate::crypto::from_base64(&enc.key);
    let iv = crate::crypto::from_base64(&enc.iv);
    let cipher = crate::crypto::from_base64(cipher);

    let (Ok(key), Ok(iv), Ok(cipher)) = (key, iv, cipher) else {
        return Ok(RevealTextReply::fail("decrypt_failed", "闪照已损坏"));
    };

    match crate::crypto::open_chunk(&key, &iv, 0, &cipher) {
        Ok(plain) => {
            let Ok(text) = String::from_utf8(plain) else {
                return Ok(RevealTextReply::fail("decrypt_failed", "闪照已损坏"));
            };

            Ok(RevealTextReply {
                ok: true,
                code: None,
                message: None,
                content: Some(text),
                // 老数据可能没存；给一个保守的默认值，而不是让界面自己猜。
                reveal_sec: Some(payload.reveal_sec.unwrap_or(5)),
            })
        }
        Err(err) => {
            // tag 不对 / key 不匹配 / 密文被改：都不重试（重试也是坏的）。
            eprintln!("[cheers] 闪照解密失败（{}）：{err}", payload.msg_id);
            Ok(RevealTextReply::fail("decrypt_failed", "闪照已损坏"))
        }
    }
}

impl RevealTextReply {
    /// 失败应答。
    fn fail(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            code: Some(code),
            message: Some(message.into()),
            content: None,
            reveal_sec: None,
        }
    }
}

/// 揭开一张图片闪照（FR-B5）：密文读进内存 → 逐块解密 → base64 data URL。
///
/// 全程不落明文、不写临时文件、不进日志（protocol §8.1）。
/// 返回 data URL 而不是资产协议路径：后者会把"这台机器上的任意路径"变成
/// WebView 可请求的资源，而闪照路径恰恰是最不该被随手引用的。
///
/// 松手/倒计时结束由前端调 [`burn_message`] 焚毁；这里只负责"看一眼"。
#[tauri::command]
pub async fn reveal_burn_image(
    state: State<'_, AppState>,
    msg_id: String,
) -> Result<ImagePreviewReply, String> {
    let reply = reveal_burn_image_inner(&state, &msg_id).await;
    if !reply.ok {
        eprintln!(
            "[cheers] 揭开图片闪照失败（{msg_id}）：{}",
            reply.code.unwrap_or("unknown")
        );
    }
    Ok(reply)
}

/// [`reveal_burn_image`] 的实现体。抽出来只为在一处记录失败原因：
/// 每个提前返回各写一行日志，迟早漏掉一条，而漏掉的往往正是现场那条。
async fn reveal_burn_image_inner(state: &AppState, msg_id: &str) -> ImagePreviewReply {
    let Some(owner) = state.hub.owner_id().await else {
        return ImagePreviewReply {
            ok: false,
            code: Some("not_logged_in"),
            data_url: None,
            size: None,
        };
    };
    let Some(store) = state.local_store().await else {
        return ImagePreviewReply {
            ok: false,
            code: Some("storage"),
            data_url: None,
            size: None,
        };
    };

    let payload = match store.burn_payload(&owner, msg_id.trim()).await {
        Ok(Some(payload)) => payload,
        Ok(None) => {
            return ImagePreviewReply {
                ok: false,
                code: Some("not_burn"),
                data_url: None,
                size: None,
            }
        }
        Err(err) => {
            eprintln!("[cheers] 读取图片闪照失败：{err}");
            return ImagePreviewReply {
                ok: false,
                code: Some("storage"),
                data_url: None,
                size: None,
            };
        }
    };

    if payload.burned_at.is_some() {
        return ImagePreviewReply {
            ok: false,
            code: Some("burned"),
            data_url: None,
            size: None,
        };
    }

    let (Some(enc), Some(path)) = (payload.enc, payload.local_path.clone()) else {
        // 传输还没完成（没有 localPath）或材料已被清：都不是"能看"的状态。
        return ImagePreviewReply {
            ok: false,
            code: Some("not_ready"),
            data_url: None,
            size: None,
        };
    };

    let (Ok(key), Ok(iv)) = (
        crate::crypto::from_base64(&enc.key),
        crate::crypto::from_base64(&enc.iv),
    ) else {
        return ImagePreviewReply {
            ok: false,
            code: Some("decrypt_failed"),
            data_url: None,
            size: None,
        };
    };

    // 上限防 OOM：解密后要整体进内存再转 base64（base64 还会再涨 1/3）。
    // 12 MB 的密文对应约 12 MB 明文，足够覆盖"图片闪照"的实际用法。
    const MAX_BURN_IMAGE: usize = 12 * 1024 * 1024;
    let meta = match tokio::fs::metadata(&path).await {
        Ok(meta) => meta,
        Err(_) => {
            return ImagePreviewReply {
                ok: false,
                code: Some("not_found"),
                data_url: None,
                size: None,
            }
        }
    };
    if meta.len() as usize > MAX_BURN_IMAGE {
        return ImagePreviewReply {
            ok: false,
            code: Some("too_large"),
            data_url: None,
            size: Some(meta.len()),
        };
    }

    let cipher = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return ImagePreviewReply {
                ok: false,
                code: Some("io_error"),
                data_url: None,
                size: Some(meta.len()),
            }
        }
    };

    // 逐块解密：密文块 = 明文块 + 16 字节 tag，序号就是 FILE_CHUNK 的 seq。
    let mut plain = Vec::with_capacity(cipher.len());
    let mut seq: u32 = 0;
    let mut offset = 0usize;
    while offset < cipher.len() {
        let end =
            (offset + crate::net::file::CHUNK_SIZE + crate::crypto::TAG_LEN).min(cipher.len());
        match crate::crypto::open_chunk(&key, &iv, seq, &cipher[offset..end]) {
            Ok(block) => plain.extend_from_slice(&block),
            Err(err) => {
                // 密文损坏：不重试，界面显示"闪照已损坏"。
                eprintln!(
                    "[cheers] 图片闪照解密失败（{msg_id} seq={seq}）：{err}；密文 {} 字节，块上限 {}",
                    cipher.len(),
                    crate::net::file::CHUNK_SIZE + crate::crypto::TAG_LEN
                );
                return ImagePreviewReply {
                    ok: false,
                    code: Some("decrypt_failed"),
                    data_url: None,
                    size: Some(meta.len()),
                };
            }
        }
        offset = end;
        seq += 1;
    }

    let Some(mime) = payload.name.as_deref().and_then(|name| image_mime(name)) else {
        return ImagePreviewReply {
            ok: false,
            code: Some("not_found"),
            data_url: None,
            size: Some(plain.len() as u64),
        };
    };

    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(&plain);
    ImagePreviewReply {
        ok: true,
        code: None,
        data_url: Some(format!("data:{mime};base64,{encoded}")),
        size: Some(plain.len() as u64),
    }
}

/// 按文件名推断图片 mime。非图片返回 `None`。
fn image_mime(name: &str) -> Option<&'static str> {
    let ext = std::path::Path::new(name)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase();

    match ext.as_str() {
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// 焚毁一条闪照的结果。
#[derive(Debug, Clone, Serialize)]
pub struct BurnReply {
    /// 库里的状态是否已经变成"已焚毁"。
    pub ok: bool,

    /// `cleanup_failed` 表示库改了但磁盘密文没删掉——界面要如实提示，
    /// 不能显示成"已彻底删除"（protocol §8.4）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,

    /// 面向用户的说明。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// 焚毁一条闪照（FR-B4）：置 `burnedAt` → 删磁盘密文 → 清残留字段。
///
/// 三步顺序不能换：先改库保证"已销毁"立刻对所有入口生效（刷新、重开窗口都看不到），
/// 再删文件；删失败就把 `enc`/`localPath` 留着，下次启动重试。
#[tauri::command]
pub async fn burn_message(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    msg_id: String,
) -> Result<BurnReply, String> {
    use tauri::Emitter as _;

    let Some(owner) = state.hub.owner_id().await else {
        return Ok(BurnReply {
            ok: false,
            code: Some("not_logged_in"),
            message: Some("尚未登录".to_owned()),
        });
    };
    let Some(store) = state.local_store().await else {
        return Ok(BurnReply {
            ok: false,
            code: Some("storage"),
            message: Some("本地库不可用，闪照未能彻底删除".to_owned()),
        });
    };

    let msg_id = msg_id.trim().to_owned();

    let cleanup = match store.burn_message(&owner, &msg_id).await {
        Ok(cleanup) => cleanup,
        Err(err) => {
            eprintln!("[cheers] 闪照焚毁写库失败（{msg_id}）：{err}");
            return Ok(BurnReply {
                ok: false,
                code: Some("storage"),
                message: Some("闪照未能彻底删除，请稍后重试".to_owned()),
            });
        }
    };

    // `None` = 已经烧过（重复调用）：状态已正确，不需要再删一次文件。
    let Some(cleanup) = cleanup else {
        return Ok(BurnReply {
            ok: true,
            code: None,
            message: None,
        });
    };

    let mut file_error = None;
    if let Some(path) = cleanup.local_path.as_deref() {
        if let Err(err) = remove_burn_file(path).await {
            eprintln!("[cheers] 闪照密文删除失败（{path}）：{err}");
            file_error = Some(err);
        }
    }

    if file_error.is_none() {
        // 文件删掉了（或本来就没有），残留字段可以清了。
        if let Err(err) = store.clear_burn_residue(&owner, &msg_id).await {
            eprintln!("[cheers] 闪照残留字段清理失败（{msg_id}）：{err}");
        }
    }

    // 通知界面：气泡从"揭开中"切到"已销毁"。用事件而不是只靠命令返回，
    // 这样另一个窗口/另一个会话视图里的同一条也会同步。
    let _ = app.emit(
        "burn:burned",
        serde_json::json!({
            "msgId": msg_id,
            "cleaned": file_error.is_none(),
        }),
    );

    if let Some(err) = file_error {
        return Ok(BurnReply {
            ok: true,
            code: Some("cleanup_failed"),
            message: Some(format!("闪照已标记销毁，但磁盘密文未能删除：{err}")),
        });
    }

    Ok(BurnReply {
        ok: true,
        code: None,
        message: None,
    })
}

/// 24 小时未查看的闪照 + 上次没清干净的残留：登录后跑一次。
#[tauri::command]
pub async fn purge_expired_burns(state: State<'_, AppState>) -> Result<PurgeReply, String> {
    let Some(owner) = state.hub.owner_id().await else {
        return Ok(PurgeReply::empty("not_logged_in"));
    };
    let Some(store) = state.local_store().await else {
        return Ok(PurgeReply::empty("storage"));
    };

    // 24 小时：闪照的承诺是"最多留一天"，与 FR-B7 一致。
    let cutoff = now_millis() - 24 * 60 * 60 * 1000;
    let mut purged = 0u64;
    let mut cleaned = 0u64;
    let mut failed = 0u64;

    // 分页：一次全表 find 在有历史数据的库上会把启动拖到十几秒。
    loop {
        let batch = match store.expired_burns(&owner, cutoff, 100).await {
            Ok(batch) => batch,
            Err(err) => {
                eprintln!("[cheers] 闪照过期扫描失败：{err}");
                break;
            }
        };

        if batch.is_empty() {
            break;
        }

        let count = batch.len();
        for item in batch {
            // 先焚毁（幂等），再删文件。删不掉就留给下一次启动。
            match store.burn_message(&owner, &item.msg_id).await {
                Ok(Some(_)) => purged += 1,
                Ok(None) => {}
                Err(err) => {
                    eprintln!("[cheers] 过期闪照焚毁失败（{}）：{err}", item.msg_id);
                    failed += 1;
                }
            }

            if let Some(path) = item.local_path.as_deref() {
                if remove_burn_file(path).await.is_err() {
                    failed += 1;
                }
            }
        }

        // 这一批清完还查得到同样的记录，说明库没写进去：跳出，避免死循环。
        if count < 100 {
            break;
        }
    }

    // 上次删文件失败的：这里重试。
    if let Ok(residue) = store.pending_burn_cleanup(&owner, 100).await {
        for item in residue {
            let mut ok = true;
            if let Some(path) = item.local_path.as_deref() {
                if remove_burn_file(path).await.is_err() {
                    ok = false;
                }
            }
            if ok {
                let _ = store.clear_burn_residue(&owner, &item.msg_id).await;
                cleaned += 1;
            } else {
                failed += 1;
            }
        }
    }

    Ok(PurgeReply {
        ok: true,
        code: None,
        purged,
        cleaned,
        failed,
    })
}

/// 过期闪照清理的结果。字段用于日志与"关于/状态栏"这类可观测位置。
#[derive(Debug, Clone, Serialize)]
pub struct PurgeReply {
    /// 是否成功跑完（部分失败仍算跑完，失败数在 `failed`）。
    pub ok: bool,

    /// `not_logged_in` / `storage`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,

    /// 本次焚毁了几条过期闪照。
    pub purged: u64,

    /// 本次清掉了几条上次残留的密文。
    pub cleaned: u64,

    /// 清理失败的条数（下次启动会再试）。
    pub failed: u64,
}

impl PurgeReply {
    fn empty(code: &'static str) -> Self {
        Self {
            ok: false,
            code: Some(code),
            purged: 0,
            cleaned: 0,
            failed: 0,
        }
    }
}

/// 删一个密文文件。重试 3 次（杀毒/索引服务会短暂占用），`NotFound` 视为成功。
async fn remove_burn_file(path: &str) -> Result<(), String> {
    use std::io::ErrorKind;

    for attempt in 0..3 {
        match tokio::fs::remove_file(path).await {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) if attempt < 2 => {
                // 占用通常是瞬时的（索引/杀毒扫描）；留一行日志便于排查"为什么重试了"。
                eprintln!("[cheers] 密文删除失败，重试（{path}）：{err}");
                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            }
            Err(err) => return Err(err.to_string()),
        }
    }

    Err("重试后仍无法删除".to_owned())
}

/// 当前毫秒时间戳。
fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0)
}

/// 本机证书指纹（FR-E5，关于页展示）。
///
/// 从身份目录读（`load_or_create` 在缺证书时会现场生成一张，与登录路径同一套逻辑），
/// 而不是问 P2P 监听器：设置页在登录后也可能先于监听器就绪被打开，
/// 而"关于页没有指纹"会让用户以为程序坏了。
#[tauri::command]
pub async fn identity_fingerprint() -> Result<String, String> {
    let dir = crate::config::identity_dir();

    tauri::async_runtime::spawn_blocking(move || {
        Identity::load_or_create(&dir)
            .map(|identity| identity.fingerprint().to_owned())
            .map_err(|err| format!("读取本机证书失败：{err}"))
    })
    .await
    .map_err(|err| format!("读取本机证书失败：{err}"))?
}

#[cfg(test)]
mod avatar_validation_tests {
    use super::{is_valid_avatar, MAX_AVATAR_LEN};

    const JPEG: &str = "data:image/jpeg;base64,/9j/4AAQSkZJRgABAQAAAQABAAD/2Q==";

    #[test]
    fn 内置头像编号_通过() {
        assert!(is_valid_avatar("a1"));
        assert!(is_valid_avatar("a12"));
    }

    #[test]
    fn 三种白名单格式_通过() {
        assert!(is_valid_avatar(JPEG));
        assert!(is_valid_avatar("data:image/png;base64,iVBORw0KGgo="));
        assert!(is_valid_avatar(
            "data:image/webp;base64,UklGRh4AAABXRUJQVlA4TBE="
        ));
    }

    /// 最重要的一条：SVG 能内嵌脚本，渲染即 XSS，必须与服务端一起拒掉。
    #[test]
    fn svg_被拒() {
        assert!(!is_valid_avatar(
            "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4="
        ));
        assert!(!is_valid_avatar(
            "data:image/svg+xml,<svg onload=alert(1)></svg>"
        ));
    }

    #[test]
    fn 其它非白名单格式_被拒() {
        assert!(!is_valid_avatar(
            "data:image/gif;base64,R0lGODlhAQABAAAAACw="
        ));
        assert!(!is_valid_avatar("data:image/bmp;base64,Qk1v"));
        assert!(!is_valid_avatar("https://example.com/a.png"));
        assert!(!is_valid_avatar("avatar.jpg"));
        assert!(!is_valid_avatar(""));
    }

    #[test]
    fn 载荷非法_被拒() {
        assert!(!is_valid_avatar("data:image/jpeg;base64,"));
        assert!(!is_valid_avatar("data:image/jpeg;base64,!!!"));
        assert!(!is_valid_avatar("data:image/jpeg;base64,abc def"));
        assert!(!is_valid_avatar("data:image/jpeg;base64,<script>"));
    }

    /// padding 只允许末尾、最多两个；中间的 '=' 服务端也会拒。
    #[test]
    fn padding_规则与服务端一致() {
        assert!(is_valid_avatar("data:image/jpeg;base64,QUJD"));
        assert!(is_valid_avatar("data:image/jpeg;base64,QUJDRQ=="));
        assert!(!is_valid_avatar("data:image/jpeg;base64,QUJD==="));
        assert!(!is_valid_avatar("data:image/jpeg;base64,QU=JD"));
    }

    #[test]
    fn 超过长度上限_被拒() {
        let oversized = format!("data:image/jpeg;base64,{}", "A".repeat(MAX_AVATAR_LEN));
        assert!(!is_valid_avatar(&oversized));

        // 恰好在上限内应当通过：上限的语义是「不超过」。
        let prefix = "data:image/jpeg;base64,";
        let exact = format!("{prefix}{}", "A".repeat(MAX_AVATAR_LEN - prefix.len()));
        assert_eq!(exact.len(), MAX_AVATAR_LEN);
        assert!(is_valid_avatar(&exact));
    }
}
