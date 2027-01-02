//! P2P 连接之上的会话层：发文本、等 `ACK`、离线补发（T3.5–T3.7）、文件传输（T4.2–T4.3）。
//!
//! 为什么单独一层而不塞进 `p2p`：`p2p` 只管"这条连接可不可信、能不能读写一帧"，
//! 一旦掺进落库、ACK 超时、队列补发，那些逻辑就无法在不建连接的情况下测试了。
//!
//! 三条顺序在本层定死（data-model §4）：
//!
//! 1. **先落库再发帧**。反过来（先发后落）会在崩溃时丢消息，而且没法重发——
//!    "发出去了但库里没有"是最难补的状态。
//! 2. **等 `ACK` 才算送达**。直连断开时普通文本退回 `queued` 等重连补发；10 秒没等到
//!    `ACK` 标 `failed`（闪照任何时候都不排队，断链直接焚毁标 `failed`）。
//! 3. **补发必须保序且串行**。前一条没 `ACK` 不放下一条；并发补发会让对方看到乱序，
//!    而乱序在聊天里是"语义错误"，不只是显示问题。
//!
//! 连接读写分离（[`crate::net::p2p::P2pSession::split`]）是这些并发的前提：
//! 读端长期阻塞在"等下一帧"，共用一把锁会让发送永远拿不到锁。
//!
//! 文件传输的四条纪律（协议 §4.3）：
//!
//! 1. **块与块之间不持写锁**。每块单独 `lock().send()`，文本帧可以在块间插队；
//!    持锁跨块会让 20 MB 的传输堵死同一连接上的所有文本。
//! 2. **接收方只接受 `seq == 期望值`**，乱序丢弃并记 `gap`，`DONE` 时直接判失败。
//! 3. **未接收就收到块 = 协议违规**，回 `FILE_ERROR{protocol_violation}`——
//!    不"先收着"，否则等于给了对方一条不点接收也能写盘的通道。
//! 4. **连接断开时清理双方在途传输**：半截 `.part` 删除、状态落库，不留幽灵传输。

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, oneshot, Mutex, RwLock};
use tokio::time::timeout;

use peerline_protocol::msg::{
    Ack, Empty, FileAccept, FileChunkHeader, FileDone, FileError, FileOffer, FileReject, P2pMsg,
    Read, Text, Typing, FILE_CHUNK,
};

use super::p2p::{should_keep, P2pInbound, P2pSession, P2pWriter, Role, SelfProfile};
use crate::crypto;
use crate::net::file::{
    digest_hex, is_image_name, new_file_id, sanitize_file_name, sha256_of_file, CHUNK_SIZE,
    EVENT_MIN_INTERVAL, EVENT_MIN_STEP, MAX_FILE_SIZE, OFFER_TIMEOUT,
};
use crate::store::files::FileCacheRecord;
use crate::store::local::{BurnMeta, EncBlob, FileMeta, MessageStatus, StoredMessage};
use crate::store::LocalStore;

/// 单条文本上限（FR-M2）。超长在客户端就拒，不产生网络请求。
pub const MAX_TEXT_CHARS: usize = 4000;

/// 离线队列上限（FR-M13）。到顶时拒绝入队并明确告知，不静默丢弃。
pub const MAX_QUEUED: u64 = 500;

/// 等 `ACK` 的超时。
pub const ACK_TIMEOUT: Duration = Duration::from_secs(10);

/// P2P 空闲多久后发 `PING`（协议 §4.6）。
///
/// 比控制通道的 90s 短：P2P 连接没有服务端保活，NAT 映射老化 / 睡眠唤醒留下的
/// 半开连接只能靠两端自己探测发现。
pub const P2P_HEARTBEAT_AFTER: Duration = Duration::from_secs(30);

/// 发出 `PING` 后等应答的宽限（协议 §4.6）。期间收到**任何**入站帧都算对端还活着。
pub const P2P_HEARTBEAT_RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);

/// 连续无应答达到这个次数判死链（协议 §4.6）：30 + 10 + 10，最坏约 50s 发现半开连接。
pub const P2P_HEARTBEAT_MAX_MISSES: u32 = 2;

/// 心跳帧的写入上限。`PING` 只有约 10 字节，10s 还写不进去说明写端已被堵死
/// （对端 TCP 窗口不消费，或慢速文件块长期占着写锁），链路已不可用。
const P2P_HEARTBEAT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// P2P 心跳参数（协议 §4.6）。
///
/// 默认值就是线上的三个常量；做成字段是为了让测试注入毫秒级周期——
/// 一条"50 秒才判死"的用例没人愿意等，也没必要。
#[derive(Debug, Clone, Copy)]
pub struct HeartbeatConfig {
    /// 连续多久没有入站帧就发 `PING`。
    pub after: Duration,
    /// 发出 `PING` 后等多久算一次无应答。
    pub response_timeout: Duration,
    /// 连续多少次无应答判死链。
    pub max_misses: u32,
}

impl Default for HeartbeatConfig {
    fn default() -> Self {
        Self {
            after: P2P_HEARTBEAT_AFTER,
            response_timeout: P2P_HEARTBEAT_RESPONSE_TIMEOUT,
            max_misses: P2P_HEARTBEAT_MAX_MISSES,
        }
    }
}

/// 队列里一次取多少条补发。取太多会让"中途断线"时已标记的状态过于乐观。
const FLUSH_BATCH: i64 = 50;

/// 会话列表里闪照的摘要。不含正文、不含文件名（FR-B10）。
pub const BURN_PREVIEW: &str = "[闪照]";

/// 闪照算法标识（写进 `enc.alg`，方便以后换算法时能识别旧数据）。
const BURN_ALG: &str = "A256GCM";

/// 会话层对外事件。`events.rs` 负责翻成 `域:动作` 的 Tauri 事件。
#[derive(Debug, Clone)]
pub enum MsgEvent {
    /// 收到一条新消息（已去重、已落库）。
    ///
    /// `message` 装箱：文件事件的元数据比它小一个量级，不装箱时每个事件
    /// 都按最大变体分配，进度事件一多就是白花的内存与拷贝。
    New {
        /// 对方 userId。
        peer_id: String,
        /// 消息本体。
        message: Box<StoredMessage>,
    },
    /// 对端的输入状态（`TYPING(23)`）。
    ///
    /// 只做界面提示：**不落库、不 ACK、不进摘要**（protocol §4.4）。
    Typing {
        /// 对方 userId。
        peer_id: String,
        /// `true` = 正在输入，`false` = 停止。
        is_typing: bool,
    },
    /// 某条消息的状态变了（`sending` → `delivered` / `failed`）。
    Status {
        /// 对方 userId。
        peer_id: String,
        /// 消息 id。
        msg_id: String,
        /// 新状态。
        status: MessageStatus,
    },
    /// 文件传输进度（节流后）。只推进度条，**不落库**——库里只在状态切换时写
    /// `transferred`，逐块写库会把 20 MB 的传输变成 3200 次写放大。
    FileProgress {
        /// 对方 userId。
        peer_id: String,
        /// 消息 id。
        msg_id: String,
        /// 块归属键。
        file_id: u32,
        /// 已传字节数。
        transferred: u64,
        /// 总字节数。
        total: u64,
        /// 最近约 1 秒的速率（字节/秒）。
        bps: u64,
    },
    /// 文件传输阶段切换（终态必发）。
    FileState {
        /// 对方 userId。
        peer_id: String,
        /// 消息 id。
        msg_id: String,
        /// 块归属键。
        file_id: u32,
        /// 新阶段（[`crate::net::file::FileState::as_str`]）。
        state: String,
        /// 失败/取消原因码（协议 §4.3）。
        reason: Option<String>,
        /// 接收完成后的落盘路径（只有"本端收到的文件"才有）。
        ///
        /// 必须随终态一起推给界面：卡片上的「打开文件夹」依赖它，
        /// 只写库不带路径的话，用户要重开会话才看得见这个按钮。
        local_path: Option<String>,
    },
    /// 当前直连已断开（内部信号，不推给前端）。
    ///
    /// 转发任务收到后检查该好友是否还有 `queued` 消息，有就主动重连补发，
    /// 不再干等对端下一次上线（`Presence`）。
    LinkLost {
        /// 对方 userId。
        peer_id: String,
    },
}

/// 发送结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendOutcome {
    /// 已送达（收到 `ACK`）。
    Delivered {
        /// 消息 id。
        msg_id: String,
    },
    /// 对方不在线或直连中断，已压入本地队列（重连后自动补发）。
    Queued {
        /// 消息 id。
        msg_id: String,
    },
    /// 发出去了但没等到 `ACK`。
    Failed {
        /// 消息 id。
        msg_id: String,
        /// 失败原因码。
        reason: &'static str,
    },
}

/// 发送失败（本地就不该发出去的情况）。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// 未登录。
    #[error("尚未登录，无法发送消息")]
    NotLoggedIn,

    /// 内容为空。
    #[error("消息不能为空")]
    Empty,

    /// 超过 4000 字符。
    #[error("消息过长（{len} 字符，上限 {max}）")]
    TooLong {
        /// 实际字符数。
        len: usize,
        /// 上限。
        max: usize,
    },

    /// 队列满。
    #[error("离线待发已满（上限 {max} 条），请等待对方上线")]
    QueueFull {
        /// 上限。
        max: u64,
    },

    /// 本地库写入失败。**不降级为"直接发"**：先落库再发是硬顺序。
    #[error("本地库写入失败：{0}")]
    Storage(String),

    /// 闪照要求对方在线（FR-B11）：发出即焚，没有原文可供补发。
    #[error("闪照需要对方在线")]
    BurnRequiresOnline,
}

/// 文件传输的键：`(对端 userId, fileId)`。
type FileKey = (String, u32);

/// 一条已建立的连接：只留下写端，读端被独立的读任务持有。
#[derive(Clone)]
struct LinkHandle {
    writer: Arc<Mutex<P2pWriter>>,
    /// 这条是本端发起的还是接下的。双连去重要判断"该留哪一条"，只看 id 不够：
    /// 两条连接的 `role` 不同，同一条在两端看到的 `role` 也相反。
    role: Role,
}

/// 一条正在等 `ACK` 的发送：记下它走的是哪条连接。
///
/// 只按 `peer_id` 批量中止会误伤「旧链断开、新链刚建好时刚发出的消息」——
/// 同一好友可以换连接，只有 `writer` 指针相同才说明消息真的死在这条链上。
struct PendingAck {
    peer_id: String,
    writer: Arc<Mutex<P2pWriter>>,
    reply: oneshot::Sender<()>,
}

// ---------------------------------------------------------------------------
// 文件传输（T4.2–T4.3）
// ---------------------------------------------------------------------------

/// 对端对 `FILE_OFFER` 的表态。
#[derive(Debug, Clone)]
enum FileReply {
    /// 同意接收，开始传块。
    Accepted,
    /// 拒绝（帧里带的 reason，通常是"磁盘空间不足"这类对端说明）。
    Rejected(String),
    /// 对端报错（`FILE_ERROR` 的 reason）。
    Error(String),
}

/// 一条在途传输的取消句柄。发送与接收共用：`file_cancel` 只置位，
/// 各自的循环在块边界看到标志后自行清理——**不在别的任务里替它删文件**，
/// 那会和正在写的循环竞态。
///
/// 取消要带原因：`canceled`（用户主动）与 `io_error`（连接断开）在界面上
/// 是两句话，收尾时按这里存的原因落库。
#[derive(Debug)]
pub struct ActiveTransfer {
    /// 消息幂等键（落库定位用）。
    pub msg_id: String,
    /// 取消标志。
    pub cancel: Arc<AtomicBool>,
    /// 取消原因；`None` 表示未取消。
    cancel_reason: std::sync::Mutex<Option<&'static str>>,
}

impl ActiveTransfer {
    /// 请求取消（幂等：后一次原因不覆盖前一次）。
    fn request_cancel(&self, reason: &'static str) {
        let mut slot = self.cancel_reason.lock().expect("取消原因锁不可用");
        if slot.is_none() {
            *slot = Some(reason);
        }
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// 取走取消原因；返回 `None` 表示没有取消请求。
    fn take_cancel_reason(&self) -> Option<&'static str> {
        if !self.cancel.load(Ordering::Relaxed) {
            return None;
        }
        self.cancel_reason
            .lock()
            .expect("取消原因锁不可用")
            .take()
            .or(Some("canceled"))
    }
}

/// 已登记、尚未被接收方表态的提议。内存态：进程重启后这些提议
/// 无法再被接受（对端早就超时了），界面按 `offered` 显示但按钮给"已失效"。
#[derive(Debug, Clone)]
struct IncomingOffer {
    msg_id: String,
    name: String,
    size: u64,
    sha256: String,
    /// 闪照图片的解密材料；普通文件为 `None`。
    burn: Option<BurnCipher>,
}

/// 一份闪照的原始 key / iv（32 + 8 字节）。
///
/// 不用 `Vec<u8>` 是为了让"长度不对"在构造处就被拒绝——每次用到 key 的地方
/// 再校验一遍长度，迟早有一处忘了。
#[derive(Debug, Clone, Copy)]
struct BurnCipher {
    key: [u8; crypto::KEY_LEN],
    iv: [u8; crypto::IV_LEN],
}

/// 接收中的文件上下文。块按序写入 `.part`，哈希随写随算。
struct RecvContext {
    msg_id: String,
    /// 半截文件。同步 `std::fs::File`：64 KiB 的顺序写不值得为此引入异步文件
    /// 句柄的生命周期管理，写盘耗时相对网络可以忽略。
    file: std::fs::File,
    /// 下一个期望到达的块号。
    expected_seq: u32,
    /// 随块推进的哈希（对**明文**算；闪照加密在 T4.8 接入时替换这一步）。
    sha: ring::digest::Context,
    transferred: u64,
    /// 出现过乱序丢弃即置位：`DONE` 时不再看哈希，直接判失败
    /// （缺块的哈希不可能对，提前短路省一次全文件比对）。
    gap: bool,
    /// 取消请求（原因与发送侧同一套语义）。
    cancel: Arc<AtomicBool>,
    cancel_reason: std::sync::Mutex<Option<&'static str>>,
    /// 节流：上次进度事件的时间与已传量。
    last_event: Instant,
    last_event_transferred: u64,
    part_path: PathBuf,
    /// 元数据（落库用）。
    name: String,
    size: u64,
    expected_sha: String,
    /// 闪照图片：逐块解密后再算哈希、写密文；普通文件为 `None`。
    burn: Option<BurnCipher>,
}

impl RecvContext {
    /// 请求取消（幂等）。
    fn request_cancel(&self, reason: &'static str) {
        let mut slot = self.cancel_reason.lock().expect("取消原因锁不可用");
        if slot.is_none() {
            *slot = Some(reason);
        }
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// 取走取消原因；返回 `None` 表示没有取消请求。
    fn take_cancel_reason(&self) -> Option<&'static str> {
        if !self.cancel.load(Ordering::Relaxed) {
            return None;
        }
        self.cancel_reason
            .lock()
            .expect("取消原因锁不可用")
            .take()
            .or(Some("canceled"))
    }
}

/// 发起一次传输的结果。传输本身在后台任务里跑，界面靠事件看进度。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendFileStart {
    /// 消息幂等键（气泡 identity）。
    pub msg_id: String,
    /// 块归属键（取消命令的参数）。
    pub file_id: u32,
    /// 总字节数。
    pub total: u64,
    /// `file` / `image`。
    pub msg_type: String,
}

/// 发起传输的本地失败。**全部是"还没发帧就失败"**：
/// 一旦 `OFFER` 出门，后续失败走 `file:state` 事件，不再走这个返回值。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendFileError {
    /// 未登录。
    #[error("尚未登录，无法发送文件")]
    NotLoggedIn,

    /// 对方不在线。文件不走离线队列：没有直连就没有传输，队列解决不了它。
    #[error("对方不在线，无法发送文件")]
    PeerOffline,

    /// 文件不存在或不是普通文件。
    #[error("文件不存在")]
    NotFound,

    /// 超过 200 MB（FR-FL7：选择时就拒，不发起传输）。
    #[error("文件过大（{size} 字节，上限 {max}）")]
    TooLarge {
        /// 实际大小。
        size: u64,
        /// 上限。
        max: u64,
    },

    /// 文件名无法辨认。
    #[error("文件名无效")]
    InvalidName,

    /// 读文件失败。
    #[error("读取文件失败：{0}")]
    Io(String),

    /// 本地库写入失败。
    #[error("本地库写入失败：{0}")]
    Storage(String),

    /// 连接已断开。
    #[error("连接已断开，文件未发出")]
    ConnectionLost,
}

/// 对端在传输中途发来的错误原因 → 界面文案由**前端**集中映射（`stores/file.ts`），
/// 文件 / 图片消息的会话列表摘要（FR-M1、FR-FL8）。
fn file_preview(name: &str, msg_type: &str) -> String {
    if msg_type == "image" {
        format!("[图片] {name}")
    } else {
        format!("[文件] {name}")
    }
}

/// P2P 会话中心。所有 Tauri 命令共享一份（放在 `AppState` 里）。
#[derive(Clone)]
pub struct P2pHub {
    owner: Arc<RwLock<Option<SelfProfile>>>,
    store: Arc<RwLock<Option<LocalStore>>>,
    links: Arc<Mutex<HashMap<String, LinkHandle>>>,
    /// 等待 `ACK` 的消息：`msgId` → 等待项（含它所属的那条连接）。
    pending: Arc<Mutex<HashMap<String, PendingAck>>>,
    /// 正在补发的会话，用于防抖（一次上线可能触发多个事件）。
    flushing: Arc<Mutex<HashSet<String>>>,
    /// 正在因断链重连的会话，防止并发发送一起失败时同时发起几十次握手。
    reconnecting: Arc<Mutex<HashSet<String>>>,
    /// 等 `FILE_OFFER` 表态的发送方：`(peerId, fileId)` → 回执通道。
    ///
    /// **先登记再发 OFFER**：如果后登记，对端反应快时 ACCEPT 会在登记前到达，
    /// 回执被丢进空通道，发送方只能白等 60 秒。
    file_waiters: Arc<Mutex<HashMap<FileKey, oneshot::Sender<FileReply>>>>,
    /// 在途传输：`(peerId, fileId)` → 取消句柄。
    transfers: Arc<Mutex<HashMap<FileKey, Arc<ActiveTransfer>>>>,
    /// 已登记未表态的接收提议：`(peerId, fileId)` → 元数据。
    incoming: Arc<Mutex<HashMap<FileKey, IncomingOffer>>>,
    /// 接收中的文件：`(peerId, fileId)` → 写入上下文。
    receiving: Arc<Mutex<HashMap<FileKey, RecvContext>>>,
    /// 已取消传输的墓碑：取消后迟到的块静默丢弃，不回协议违规吓对端。
    canceled_keys: Arc<Mutex<HashSet<FileKey>>>,
    /// 每条 P2P 连接的读循环自带心跳，参数在这里统一注入（协议 §4.6）。
    heartbeat: HeartbeatConfig,
    events: mpsc::UnboundedSender<MsgEvent>,
}

impl P2pHub {
    /// 构造。`events` 是给上层的出口（UI 事件）。
    pub fn new(
        owner: Arc<RwLock<Option<SelfProfile>>>,
        store: Arc<RwLock<Option<LocalStore>>>,
        events: mpsc::UnboundedSender<MsgEvent>,
    ) -> Self {
        Self {
            owner,
            store,
            links: Arc::new(Mutex::new(HashMap::new())),
            pending: Arc::new(Mutex::new(HashMap::new())),
            flushing: Arc::new(Mutex::new(HashSet::new())),
            reconnecting: Arc::new(Mutex::new(HashSet::new())),
            file_waiters: Arc::new(Mutex::new(HashMap::new())),
            transfers: Arc::new(Mutex::new(HashMap::new())),
            incoming: Arc::new(Mutex::new(HashMap::new())),
            receiving: Arc::new(Mutex::new(HashMap::new())),
            canceled_keys: Arc::new(Mutex::new(HashSet::new())),
            heartbeat: HeartbeatConfig::default(),
            events,
        }
    }

    /// 当前登录身份。未登录返回 `None`——**不缓存**，登出后必须立刻失效。
    pub async fn owner_id(&self) -> Option<String> {
        self.owner.read().await.as_ref().map(|p| p.user_id.clone())
    }

    /// 某条连接是否在池里。UI 判断"能不能直接发"用。
    pub async fn is_online(&self, peer_id: &str) -> bool {
        self.links.lock().await.contains_key(peer_id)
    }

    /// 标记开始一次断链重连；已有重连在进行时返回 `false`，调用方直接退出。
    pub(crate) async fn begin_reconnect(&self, peer_id: &str) -> bool {
        self.reconnecting.lock().await.insert(peer_id.to_owned())
    }

    /// 重连流程结束（无论成败），允许下一次断链再触发。
    pub(crate) async fn end_reconnect(&self, peer_id: &str) {
        self.reconnecting.lock().await.remove(peer_id);
    }

    /// 把一条连接从池里摘除，并立即中止**写在这条连接上**的所有 ACK 等待者。
    ///
    /// 两个细节缺一不可：
    /// - `Arc::ptr_eq`：旧连接被新连接顶替后再退出，绝不能把池里的新连接删掉，
    ///   也不能停掉新连接的在途文件传输；
    /// - 按 `writer` 过滤 `pending`：只唤醒真正死在这条链上的发送方，它们收到
    ///   `Err(RecvError)` 后立刻收尾（普通文本退回 `queued`、闪照焚毁），不再白等 10s。
    ///
    /// 返回 `(是否摘掉了当前池内连接, 中止的等待者数量)`。
    async fn retire_link(&self, peer_id: &str, writer: &Arc<Mutex<P2pWriter>>) -> (bool, usize) {
        let removed_current = {
            let mut links = self.links.lock().await;
            match links.get(peer_id) {
                Some(current) if Arc::ptr_eq(&current.writer, writer) => {
                    links.remove(peer_id);
                    true
                }
                _ => false,
            }
        };

        let aborted = {
            let mut pending = self.pending.lock().await;
            let keys: Vec<String> = pending
                .iter()
                .filter(|(_, item)| item.peer_id == peer_id && Arc::ptr_eq(&item.writer, writer))
                .map(|(key, _)| key.clone())
                .collect();
            let count = keys.len();
            for key in keys {
                // remove 即 drop sender，所有对应 `reply_rx` 立即醒来。
                pending.remove(&key);
            }
            count
        };

        if removed_current {
            self.fail_peer_transfers(peer_id).await;
        }

        (removed_current, aborted)
    }

    fn emit_link_lost(&self, peer_id: &str) {
        let _ = self.events.send(MsgEvent::LinkLost {
            peer_id: peer_id.to_owned(),
        });
    }

    async fn store(&self) -> Option<LocalStore> {
        self.store.read().await.clone()
    }

    /// 某位好友还压着几条待发消息。
    ///
    /// 好友上线时用它决定「要不要为这个人建连」：上线是高频事件，
    /// 没有待发消息还去握手，只会在两端各留一条空转的连接。
    pub async fn queued_for_peer(&self, peer_id: &str) -> usize {
        let (Some(owner), Some(store)) = (self.owner_id().await, self.store().await) else {
            return 0;
        };

        store
            .queued_for(&owner, peer_id, 1)
            .await
            .map(|items| items.len())
            .unwrap_or(0)
    }

    /// 有哪些会话还压着待发消息（登录后主动补发用）。
    ///
    /// 与 [`Self::queued_for_peer`] 正好互补：那个回答"这个人压了几条"，这个回答"谁压着"。
    /// 少了它，登录时对方**本来就在线**的情况永远补发不出去：`friend:presence`
    /// 只在状态变化时来，人家早就在线了，我们等不到那条事件，队列就一直躺着。
    pub async fn peers_with_queued(&self, limit: i64) -> Vec<String> {
        let (Some(owner), Some(store)) = (self.owner_id().await, self.store().await) else {
            return Vec::new();
        };

        match store.queued(&owner, limit).await {
            Ok(items) => {
                let mut seen = HashSet::new();
                items
                    .into_iter()
                    .map(|msg| msg.conv_id)
                    .filter(|peer| seen.insert(peer.clone()))
                    .collect()
            }
            Err(err) => {
                eprintln!("[cheers] 读取待发队列失败：{err}");
                Vec::new()
            }
        }
    }

    /// 接管一条已认证的 P2P 连接：去重、拆成读写两半、起读任务，并触发一次补发。
    ///
    /// **这里是双端同时发起（D2）唯一一次去重判定。** 两端几乎同时连会各建一条，
    /// 必须收敛成同一条：留两条的话每条消息都会收到两遍、各有各的 ACK，
    /// 界面上就是"同一条消息重复出现、状态反复跳"。
    ///
    /// 为什么判定放在这儿而不在握手之后由发起方自弃（旧做法）：发起方只看自己与对方的
    /// id 大小，并不知道对方到底有没有发起。结果 id 较大的一方**永远**把自己发起的连接
    /// 丢掉、又不肯收对方那条（对方也没发起），两个人从此连不上——症状是消息一直
    /// "未送达"、对面什么也收不到。现在谁都不预判，先把连接建起来，真撞车了在这里收敛。
    pub async fn attach(&self, session: P2pSession) {
        // 先把上次崩溃遗留的 `sending` 退回队列，否则它们永远不会被补发。
        // 放在 attach 里而不是登录时：这里 owner 已确定，且"有连接了才需要补发"。
        if let (Some(owner), Some(store)) = (self.owner_id().await, self.store().await) {
            match store.requeue_stuck(&owner).await {
                Ok(0) => {}
                Ok(count) => eprintln!("[cheers] 恢复 {count} 条上次未送达的消息"),
                Err(err) => eprintln!("[cheers] 恢复待发消息失败：{err}"),
            }
        }

        let peer_id = session.user_id().to_owned();
        let role = session.role();

        // 池里已经有连接才需要判：留哪一条由 `should_keep` 决定，两端对同一条连接
        // 算出同一个结论，所以不会出现"两边都删"或"两边各留一条"。
        let local_id = self.owner_id().await.unwrap_or_default();
        let keep_new = {
            let links = self.links.lock().await;
            match links.get(&peer_id) {
                // 同向（都是发起 / 都是接下）= 重连：新的直接顶替旧的。
                // 旧的那条大概率已经是半开连接，读循环未必来得及判死。
                Some(old) => old.role == role || should_keep(&local_id, &peer_id, role),
                None => true,
            }
        };

        if !keep_new {
            // 冗余的这条丢掉即可（drop 会关 TLS）。对端按同一规则也认为该留另一条，
            // 所以不必再发 BYE——它自己那边也会做同样的取舍。
            eprintln!("[cheers] P2P 冗余连接已丢弃：user={peer_id} role={role:?}");
            return;
        }

        let (mut reader, writer) = session.split();
        let writer = Arc::new(Mutex::new(writer));

        {
            let mut links = self.links.lock().await;
            // 新连接替换旧的：旧连接的读任务会在下一次读失败时退出，
            // 退出时按 `Arc::ptr_eq` 判断自己是不是"当前这条"，不会误删新的。
            links.insert(
                peer_id.clone(),
                LinkHandle {
                    writer: Arc::clone(&writer),
                    role,
                },
            );
        }

        // 读任务：负责收文本、回 ACK、唤醒等 ACK 的发送方、推进文件传输，
        // 以及空闲时发 `PING` 探测半开连接（协议 §4.6）。
        let hub = self.clone();
        let read_peer = peer_id.clone();
        tokio::spawn(async move {
            let hb = hub.heartbeat;
            // `misses`：连续几次 `PING` 没等到任何入站帧；`next_check`：下次检查时刻。
            let mut misses: u32 = 0;
            let mut next_check = Instant::now() + hb.after;

            loop {
                // 与 `ctrl_session` 同一套写法：`recv` 挂进 select，定时分支只在空闲到点时触发。
                // `recv` 本身不可取消——若恰好在读半帧时被超时分支打断，流会错位；
                // 但这要求对端发半个帧后整整一个空闲周期不出声（或链路半开），此时连接本就该死，
                // 错位后会解出非法帧并按断链收尾，fail-closed。
                tokio::select! {
                    frame = reader.recv() => match frame {
                        Ok(Some(P2pInbound::Message(msg))) => {
                            // 任何入站帧都证明链路活着：清零计数、重新开始空闲计时。
                            misses = 0;
                            next_check = Instant::now() + hb.after;

                            // BYE 是对端明确告别：立刻跳出读循环走摘链收尾，不再多等一次 TCP EOF。
                            let is_bye = matches!(msg, P2pMsg::Bye(_));
                            hub.handle_inbound(&read_peer, msg, &writer).await;
                            if is_bye {
                                break;
                            }
                        }
                        Ok(Some(P2pInbound::Chunk { header, data })) => {
                            misses = 0;
                            next_check = Instant::now() + hb.after;
                            hub.handle_inbound_chunk(&read_peer, header, data).await;
                        }
                        // 未知 type：向前兼容，继续读；帧本身仍算活着的证明。
                        Ok(None) => {
                            misses = 0;
                            next_check = Instant::now() + hb.after;
                        }
                        // 对端关闭或链路出错：这条连接作废。
                        Err(err) => {
                            eprintln!("[cheers] P2P 读循环结束（{read_peer}）：{err}");
                            break;
                        }
                    },

                    _ = tokio::time::sleep_until(next_check.into()) => {
                        // 连续 `max_misses` 次探测都没换来任何入站帧：半开连接，按死链摘除。
                        // 摘链后的收尾（唤醒 ACK 等待者、广播 LinkLost、触发重连补发）
                        // 与读错误完全同一条路径，见本任务末尾。
                        if misses >= hb.max_misses {
                            eprintln!(
                                "[cheers] P2P 心跳超时（{read_peer}）：连续 {misses} 次探测无应答，按死链摘除"
                            );
                            break;
                        }

                        let ping = P2pMsg::Ping(Empty {});
                        // 写端带超时：文件上传时 `writer` 被分块发送占用，不能让读循环堵在锁上。
                        // 写失败 / 写不进去都按死链收尾——连 10 字节的 PING 都送不出去，链路已不可用。
                        match timeout(P2P_HEARTBEAT_WRITE_TIMEOUT, async {
                            writer.lock().await.send(&ping).await
                        })
                        .await
                        {
                            Ok(Ok(())) => {}
                            Ok(Err(err)) => {
                                eprintln!("[cheers] P2P 心跳发送失败（{read_peer}）：{err}");
                                break;
                            }
                            Err(_) => {
                                eprintln!("[cheers] P2P 心跳写入超时（{read_peer}），按死链摘除");
                                break;
                            }
                        }

                        misses += 1;
                        // 发完 PING 只等一个应答宽限，不再等完整空闲周期。
                        next_check = Instant::now() + hb.response_timeout;
                    }
                }
            }

            // retire_link 内部只摘"自己这条"，并按 writer 指针中止这条链上的 ACK 等待者：
            // 新连接已经顶替进来时，不会误删新链，也不会动新链上的在途传输。
            let (removed_current, aborted) = hub.retire_link(&read_peer, &writer).await;
            if removed_current || aborted > 0 {
                hub.emit_link_lost(&read_peer);
            }
        });

        // 补发：对方刚刚可达，把压着的消息按序送出去。
        let flush_hub = self.clone();
        tokio::spawn(async move {
            flush_hub.flush_queue(&peer_id).await;
        });
    }

    /// 处理一条入站帧。
    async fn handle_inbound(&self, peer_id: &str, msg: P2pMsg, writer: &Arc<Mutex<P2pWriter>>) {
        match msg {
            P2pMsg::Text(text) => {
                // 接收侧也要挡长度：对端可能是改过的客户端，不能只信发送侧。
                if text.content.chars().count() > MAX_TEXT_CHARS {
                    eprintln!("[cheers] 丢弃超长消息（来自 {peer_id}）");
                    return;
                }

                // ACK 的含义是「我已经可靠地收下了」，所以只有**真的落库之后**才能回。
                // 落库不成就直接 return：对面 10 秒后标 failed，用户知道没送到。
                // 反过来（先 ACK 再落库、或落库失败也 ACK）会让消息静默消失，
                // 而发送方看到的是「已送达」——这是最坏的一种失败。
                let Some(owner) = self.owner_id().await else {
                    eprintln!("[cheers] 未登录时收到消息，拒绝 ACK（{peer_id}）");
                    return;
                };

                let Some(store) = self.store().await else {
                    eprintln!("[cheers] 本地库不可用，拒绝 ACK（{peer_id}）");
                    return;
                };

                let burn = text.burn == Some(true);

                // 已焚毁的重投：只回 ACK。这一步必须在 `insert_message` 去重之前——
                // 去重只能拦住"已存在"，而这里的记录存在但已被清空，
                // 走正常路径会把一条空的闪照重新上屏（"已销毁的消息复活"）。
                if burn {
                    match store.is_burned(&owner, &text.msg_id).await {
                        Ok(true) => {
                            let ack = P2pMsg::Ack(Ack {
                                msg_id: text.msg_id,
                                ts: now_millis(),
                            });
                            let _ = writer.lock().await.send(&ack).await;
                            return;
                        }
                        Ok(false) => {}
                        Err(err) => {
                            // 查不出来就不 ACK：宁可让对方重试一次，
                            // 也不能在不确定是否已焚毁时把明文重新落库。
                            eprintln!("[cheers] 闪照焚毁状态查询失败（{peer_id}）：{err}");
                            return;
                        }
                    }
                }

                // 闪照：落库时**就地加密**，明文一刻都不进库（protocol §8.2）。
                // 失败按"没收下"处理（不 ACK），而不是退化成明文存库。
                let burn_meta = if burn {
                    match encrypt_incoming_text(&text.content, text.reveal_sec) {
                        Ok(meta) => Some(meta),
                        Err(err) => {
                            eprintln!("[cheers] 闪照加密失败，拒绝 ACK（{peer_id}）：{err}");
                            return;
                        }
                    }
                } else {
                    None
                };

                let stored = StoredMessage {
                    msg_id: text.msg_id.clone(),
                    conv_id: peer_id.to_owned(),
                    direction: "in".to_owned(),
                    // 闪照的 content 必须为空：遮罩按 `enc.len` 铺块，
                    // DOM 与库里都不该出现原文。
                    content: if burn {
                        String::new()
                    } else {
                        text.content.clone()
                    },
                    ts: text.ts,
                    status: MessageStatus::Delivered.as_str().to_owned(),

                    msg_type: "text".to_owned(),
                    file_meta: None,
                    burn_meta,
                };

                match store.insert_message(&owner, &stored).await {
                    // false = 重复帧（网络抖动重传）：不重复上屏、不重复计数，但要回 ACK。
                    Ok(false) => {
                        eprintln!(
                            "[cheers] 重复消息帧（{peer_id} / {}），不重复上屏",
                            text.msg_id
                        );
                    }
                    Ok(true) => {
                        let preview = if burn {
                            BURN_PREVIEW.to_owned()
                        } else {
                            preview_of(&text.content)
                        };
                        let _ = store
                            .touch_conversation(&owner, peer_id, text.ts, &preview, 1)
                            .await;

                        let _ = self.events.send(MsgEvent::New {
                            peer_id: peer_id.to_owned(),
                            message: Box::new(stored),
                        });
                    }
                    Err(err) => {
                        eprintln!("[cheers] 消息落库失败，拒绝 ACK（{peer_id}）：{err}");
                        return;
                    }
                }

                let ack = P2pMsg::Ack(Ack {
                    msg_id: text.msg_id,
                    ts: now_millis(),
                });

                if writer.lock().await.send(&ack).await.is_err() {
                    eprintln!("[cheers] 回 ACK 失败（{peer_id}）");
                }
            }

            P2pMsg::Ack(ack) => {
                if let Some(item) = self.pending.lock().await.remove(&ack.msg_id) {
                    // 发送方可能已经超时放弃，send 失败是正常情况。
                    let _ = item.reply.send(());
                }
            }

            P2pMsg::Bye(bye) => {
                eprintln!("[cheers] 对端断开（{peer_id}）：{}", bye.reason);
            }

            // ---- 文件域（T4.2–T4.3）----
            P2pMsg::FileAccept(accept) => {
                // 只找等 OFFER 表态的发送方；找不到说明对端发了多余的 ACCEPT
                // （重复点击 / 超时后才点），静默丢弃即可。
                if let Some(reply) = self
                    .file_waiters
                    .lock()
                    .await
                    .remove(&(peer_id.to_owned(), accept.file_id))
                {
                    let _ = reply.send(FileReply::Accepted);
                }
            }

            P2pMsg::FileReject(reject) => {
                if let Some(reply) = self
                    .file_waiters
                    .lock()
                    .await
                    .remove(&(peer_id.to_owned(), reject.file_id))
                {
                    let _ = reply.send(FileReply::Rejected(reject.reason));
                }
            }

            P2pMsg::FileError(error) => {
                self.handle_file_error(peer_id, error).await;
            }

            P2pMsg::FileOffer(offer) => {
                self.handle_file_offer(peer_id, offer, writer).await;
            }

            P2pMsg::FileDone(done) => {
                self.handle_file_done(peer_id, done, writer).await;
            }

            // 输入提示：只转事件，不落库、不回 ACK（protocol §4.4）。
            // 过期的 `true` 由前端 3 秒兜底清掉——对端可能来不及发 `false` 就断线，
            // 协议侧不为此保留任何状态。
            P2pMsg::Typing(typing) => {
                let _ = self.events.send(MsgEvent::Typing {
                    peer_id: peer_id.to_owned(),
                    is_typing: typing.is_typing,
                });
            }

            // 已读回执（protocol §4.5）：对方打开会话后回的一条，表示「到这条为止已读」。
            // 不回 ACK、不落对方消息：回执丢了下次打开会再发，幂等且不影响消息送达。
            P2pMsg::Read(read) => {
                let Some(owner) = self.owner_id().await else {
                    return;
                };
                let Some(store) = self.store().await else {
                    eprintln!("[cheers] 本地库不可用，忽略已读回执（{peer_id}）");
                    return;
                };

                match store.mark_read_up_to(&owner, peer_id, &read.msg_id).await {
                    Ok(changed) => {
                        for msg_id in changed {
                            self.emit_status(peer_id, &msg_id, MessageStatus::Read);
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "[cheers] 已读回执落库失败（{peer_id} / {}）：{err}",
                            read.msg_id
                        );
                    }
                }
            }

            // 心跳（协议 §4.6）：收到 `PING` 立即回 `PONG`。
            // "链路还活着"已由读循环在收到任何入站帧时重置计时，这里只回帧——
            // 不落库、不进 UI、不回 ACK、不参与去重。
            P2pMsg::Ping(_) => {
                let pong = P2pMsg::Pong(Empty {});
                match timeout(P2P_HEARTBEAT_WRITE_TIMEOUT, async {
                    writer.lock().await.send(&pong).await
                })
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => eprintln!("[cheers] 回 PONG 失败（{peer_id}）：{err}"),
                    // 写端被占住超过上限：不回帧即可，读循环的下一次心跳检查会兜底。
                    Err(_) => {
                        eprintln!("[cheers] 回 PONG 写入超时（{peer_id}），由心跳检查兜底");
                    }
                }
            }

            // `PONG` 只用于重置心跳计时（读循环已统一处理），这里不需要做任何事。
            P2pMsg::Pong(_) => {}

            // FileChunk 走二进制分流（`P2pInbound::Chunk`），到不了这里。
            // 其余未知类型静默丢弃。
            _ => {}
        }
    }

    /// 回一条已读回执（protocol §4.5）。
    ///
    /// 只走当前 P2P 直连：不排队、不回 ACK、不落库。对方不在线时返回 `false`，
    /// 由调用方决定要不要在下次可见时重试——协议侧不为一条可丢的回执保留状态。
    pub async fn send_read(&self, peer_id: &str, msg_id: &str) -> bool {
        if msg_id.is_empty() {
            return false;
        }

        let link = self.links.lock().await.get(peer_id).cloned();
        let Some(link) = link else {
            return false;
        };

        let frame = P2pMsg::Read(Read {
            msg_id: msg_id.to_owned(),
        });
        let mut writer = link.writer.lock().await;
        writer.send(&frame).await.is_ok()
    }

    /// 告诉对端"我正在输入"（protocol §4.4）。
    ///
    /// 返回 `false` 表示没发出去（未登录 / 对方不在线 / 写失败）。**这不是错误**：
    /// 输入提示丢了就丢了，界面上少一行小字而已，不该让调用方弹提示。
    ///
    /// 节流不在这里做：这里每调一次就发一帧，节奏由调用方控制——
    /// 放进 `stores/chat.ts` 是因为"多久算一次输入"是界面手感问题，不是协议问题。
    pub async fn set_typing(&self, peer_id: &str, is_typing: bool) -> bool {
        let link = self.links.lock().await.get(peer_id).cloned();
        let Some(link) = link else {
            // 离线不发也不排队：3 秒后这条提示就没有意义了（§4.4）。
            return false;
        };

        let frame = P2pMsg::Typing(Typing { is_typing });
        let mut writer = link.writer.lock().await;
        writer.send(&frame).await.is_ok()
    }

    /// 发送一条文本。
    ///
    /// 在线：落库 `sending` → 发帧 → 等 `ACK`（10 秒）→ `delivered`。
    /// 直连中断：普通文本退回 `queued` 并触发重连补发（`(ownerId, msgId)` 唯一索引保证幂等）；
    /// 闪照断链不排队，仍走 `failed` 并焚毁。10 秒无 `ACK` 才判 `failed`（`ack_timeout`）。
    /// 离线：落库 `queued`，等对方上线由 [`Self::flush_queue`] 补发。
    ///
    /// `burn=true` 时是本端**发出即焚**：原文从不落库（`content` 存空），
    /// `ACK` 到就把状态推到 `burned`（D9：发送方只留占位）。
    /// 闪照**不允许离线发送**——补发的前提是原文还在，而原文在发出那一刻就没了。
    pub async fn send_text(
        &self,
        peer_id: &str,
        content: &str,
        msg_id: Option<String>,
        burn: bool,
    ) -> Result<SendOutcome, SendError> {
        let owner = self.owner_id().await.ok_or(SendError::NotLoggedIn)?;

        // 只把行尾的 `\r` 去掉：Windows 的换行是 `\r\n`，而协议里存 `\n`。
        // 内部换行、行首缩进都原样保留——"消息里的换行被吃掉"是可见的功能缺陷。
        let content = content.replace("\r\n", "\n");
        if content.trim().is_empty() {
            return Err(SendError::Empty);
        }

        let len = content.chars().count();
        if len > MAX_TEXT_CHARS {
            return Err(SendError::TooLong {
                len,
                max: MAX_TEXT_CHARS,
            });
        }

        // 幂等键默认由后端生成，但界面会**先**生成一个传下来：
        // 本地气泡要靠同一个 id 才能接住随后到达的 `msg:status` 事件。
        // 后端自己生成的话，事件到达时前端没有那个 id，气泡会永远停在 `sending`。
        let msg_id = msg_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let ts = now_millis();
        // 揭开时长在**发送侧**算一次下发（protocol §8.2）：接收方重算会出现
        // "两端倒计时不一样"这种没法归因的差异。
        let reveal_sec = burn.then(|| crate::crypto::reveal_sec_for(len));
        let link = self.links.lock().await.get(peer_id).cloned();

        let Some(link) = link else {
            // 闪照不进离线队列（FR-B11）：队列里躺一条"已焚毁原文"是逻辑矛盾，
            // 而补发发出的内容早就不存在了。直接给界面一个明确的拒绝。
            if burn {
                return Err(SendError::BurnRequiresOnline);
            }
            // 离线：入队。上限在入队**前**检查，不是入队后回滚。
            return self.enqueue(&owner, peer_id, &content, ts, msg_id).await;
        };

        // 在线：先落库（`sending`）再发帧。落库失败就不发——
        // 否则会出现"对方收到了、我这边没有记录"的状态，重启后无法对账。
        let stored = StoredMessage {
            msg_id: msg_id.clone(),
            conv_id: peer_id.to_owned(),
            direction: "out".to_owned(),
            // 发出即焚：本端也不留原文（D9）。气泡只显示"已发送（不可查看）"。
            content: if burn { String::new() } else { content.clone() },
            ts,
            status: MessageStatus::Sending.as_str().to_owned(),

            msg_type: "text".to_owned(),
            file_meta: None,
            // 发送方没有密文可存：它只需要"这是一条闪照 + 多久后焚毁"。
            burn_meta: burn.then_some(BurnMeta {
                burned_at: None,
                reveal_sec,
                enc: None,
            }),
        };

        if let Some(store) = self.store().await {
            store
                .insert_message(&owner, &stored)
                .await
                .map_err(|err| SendError::Storage(err.to_string()))?;
            let preview = if burn {
                BURN_PREVIEW.to_owned()
            } else {
                preview_of(&content)
            };
            let _ = store
                .touch_conversation(&owner, peer_id, ts, &preview, 0)
                .await;
        }

        self.emit_status(peer_id, &msg_id, MessageStatus::Sending);

        let (reply_tx, reply_rx) = oneshot::channel();
        self.pending.lock().await.insert(
            msg_id.clone(),
            PendingAck {
                peer_id: peer_id.to_owned(),
                writer: Arc::clone(&link.writer),
                reply: reply_tx,
            },
        );

        // 帧里仍是明文：链路已 TLS（protocol §8.2）。加密只发生在**接收方落库**这一步。
        let frame = P2pMsg::Text(Text {
            msg_id: msg_id.clone(),
            ts,
            content: content.clone(),
            burn: burn.then_some(true),
            reveal_sec,
        });

        if link.writer.lock().await.send(&frame).await.is_err() {
            self.pending.lock().await.remove(&msg_id);
            let _ = self.retire_link(peer_id, &link.writer).await;
            return self
                .finish_interrupted_text(&owner, peer_id, &msg_id, burn)
                .await;
        }

        match timeout(ACK_TIMEOUT, reply_rx).await {
            Ok(Ok(())) => {
                self.settle_text(&owner, peer_id, &msg_id, MessageStatus::Delivered, burn)
                    .await;
                Ok(SendOutcome::Delivered { msg_id })
            }
            // 回执通道被 retire_link 主动丢弃 = 这条链已经死了：普通文本退回队列等重连，
            // 不白等 10 秒，也不把一次网络抖动直接变成用户眼里的"发送失败"。
            Ok(Err(_)) => {
                self.pending.lock().await.remove(&msg_id);
                self.finish_interrupted_text(&owner, peer_id, &msg_id, burn)
                    .await
            }
            // 真超时（10 秒没 ACK）：TCP 有序可靠，要么链路半开、要么对端迟迟落不了库，
            // 这条连接本身已可疑——摘掉它并触发重连，消息本身保持 failed 交还用户判断。
            Err(_) => {
                self.pending.lock().await.remove(&msg_id);
                let (removed_current, _) = self.retire_link(peer_id, &link.writer).await;
                // D9：闪照超时也焚毁（原文本来就没留），只是状态标成 failed——
                // "以为发了其实没发"比"看到发送失败"更糟。
                self.settle_text(&owner, peer_id, &msg_id, MessageStatus::Failed, burn)
                    .await;
                if removed_current {
                    self.emit_link_lost(peer_id);
                }
                Ok(SendOutcome::Failed {
                    msg_id,
                    reason: "ack_timeout",
                })
            }
        }
    }

    /// 文本消息的状态收尾。闪照多一步：把 `burnedAt` 打上（发出即焚）。
    async fn settle_text(
        &self,
        owner: &str,
        peer_id: &str,
        msg_id: &str,
        status: MessageStatus,
        burn: bool,
    ) {
        if let Some(store) = self.store().await {
            if burn {
                if let Err(err) = store.mark_burned(owner, msg_id, status).await {
                    // 库写不进时不能静默：原文没留，但"已焚毁"也没记上，
                    // 重启后这条会显示成"发送中"，用户会以为还能再发一次。
                    eprintln!("[cheers] 闪照焚毁状态落库失败（{msg_id}）：{err}");
                }
            } else if let Err(err) = store.mark_status(owner, msg_id, status).await {
                eprintln!("[cheers] 消息状态落库失败（{msg_id}）：{err}");
            }
        }

        self.emit_status(peer_id, msg_id, status);
    }

    /// 直连中断（写失败或连接被摘除）时普通文本回队列，闪照按 D9 焚毁为 `failed`。
    ///
    /// 重投安全性由两条保证：接收方按 `(ownerId, msgId)` 去重、重投仍回 `ACK`；
    /// 发送方本地库里已有同一 `msgId`（状态从 `failed`/`sending` 改回 `queued`），
    /// 重连后 [`Self::flush_queue`] 会按同一个 `msgId` 补发。
    async fn finish_interrupted_text(
        &self,
        owner: &str,
        peer_id: &str,
        msg_id: &str,
        burn: bool,
    ) -> Result<SendOutcome, SendError> {
        if burn {
            self.settle_text(owner, peer_id, msg_id, MessageStatus::Failed, true)
                .await;
            self.emit_link_lost(peer_id);
            return Ok(SendOutcome::Failed {
                msg_id: msg_id.to_owned(),
                reason: "connection_lost",
            });
        }

        self.settle_text(owner, peer_id, msg_id, MessageStatus::Queued, false)
            .await;
        self.emit_link_lost(peer_id);
        Ok(SendOutcome::Queued {
            msg_id: msg_id.to_owned(),
        })
    }

    /// 入队（对方不在线）。
    async fn enqueue(
        &self,
        owner: &str,
        peer_id: &str,
        content: &str,
        ts: i64,
        msg_id: String,
    ) -> Result<SendOutcome, SendError> {
        let Some(store) = self.store().await else {
            // 本地库不可用时没有"队列"可言：直接告诉用户发不出去，
            // 而不是假装排队等一个永远不会发生的补发。
            return Err(SendError::Storage("本地库不可用".to_owned()));
        };

        let queued = store
            .queued_count(owner)
            .await
            .map_err(|err| SendError::Storage(err.to_string()))?;

        if queued >= MAX_QUEUED {
            return Err(SendError::QueueFull { max: MAX_QUEUED });
        }

        let stored = StoredMessage {
            msg_id: msg_id.clone(),
            conv_id: peer_id.to_owned(),
            direction: "out".to_owned(),
            content: content.to_owned(),
            ts,
            status: MessageStatus::Queued.as_str().to_owned(),

            msg_type: "text".to_owned(),
            file_meta: None,
            // 闪照在 `send_text` 里就被挡在入队之前了，这里恒为普通消息。
            burn_meta: None,
        };

        store
            .insert_message(owner, &stored)
            .await
            .map_err(|err| SendError::Storage(err.to_string()))?;

        let preview = preview_of(content);
        let _ = store
            .touch_conversation(owner, peer_id, ts, &preview, 0)
            .await;

        self.emit_status(peer_id, &msg_id, MessageStatus::Queued);

        Ok(SendOutcome::Queued { msg_id })
    }

    /// 把某会话的待发队列按序补发。
    ///
    /// 串行：前一条没 `ACK` 就停，保持队列里的顺序。中途断线时，
    /// 已送达的已改成 `delivered`，剩下的仍是 `queued`——下次上线继续。
    pub async fn flush_queue(&self, peer_id: &str) {
        // 防抖：一次上线可能触发多个事件（presence + ready）。用集合挡住重入，
        // 而不是"等一下再发"——后者只是把并发变成更难复现的竞态。
        {
            let mut flushing = self.flushing.lock().await;
            if !flushing.insert(peer_id.to_owned()) {
                return;
            }
        }

        let result = self.flush_loop(peer_id).await;

        self.flushing.lock().await.remove(peer_id);

        if let Err(err) = result {
            eprintln!("[cheers] 补发中断（{peer_id}）：{err}");
        }
    }

    async fn flush_loop(&self, peer_id: &str) -> Result<(), String> {
        let Some(owner) = self.owner_id().await else {
            return Ok(());
        };

        let Some(store) = self.store().await else {
            return Ok(());
        };

        loop {
            let Some(link) = self.links.lock().await.get(peer_id).cloned() else {
                return Ok(());
            };

            // 按会话取：不能先取"全部会话的前 N 条"再过滤——别的会话压得多时，
            // 这个会话的消息永远排不进前 N 条，表现为"对方上线了但消息不来"。
            let mine = store
                .queued_for(&owner, peer_id, FLUSH_BATCH)
                .await
                .map_err(|err| err.to_string())?;

            if mine.is_empty() {
                return Ok(());
            }

            for msg in mine {
                let frame = P2pMsg::Text(Text {
                    msg_id: msg.msg_id.clone(),
                    ts: msg.ts,
                    content: msg.content.clone(),
                    burn: None,
                    reveal_sec: None,
                });

                // 先改 sending 再发：补发的中途进程被杀时不会既不在队列又显示已送达；
                // 下次 attach 时 `requeue_stuck` 会把卡住的普通文本退回 `queued`。
                let _ = store
                    .mark_status(&owner, &msg.msg_id, MessageStatus::Sending)
                    .await;
                self.emit_status(peer_id, &msg.msg_id, MessageStatus::Sending);

                let (reply_tx, reply_rx) = oneshot::channel();
                self.pending.lock().await.insert(
                    msg.msg_id.clone(),
                    PendingAck {
                        peer_id: peer_id.to_owned(),
                        writer: Arc::clone(&link.writer),
                        reply: reply_tx,
                    },
                );

                if link.writer.lock().await.send(&frame).await.is_err() {
                    self.pending.lock().await.remove(&msg.msg_id);
                    let _ = self.retire_link(peer_id, &link.writer).await;
                    // 发不出去：退回 queued，并主动触发一次重连（不必干等上线）。
                    self.settle(&owner, peer_id, &msg.msg_id, MessageStatus::Queued)
                        .await;
                    self.emit_link_lost(peer_id);
                    return Ok(());
                }

                match timeout(ACK_TIMEOUT, reply_rx).await {
                    Ok(Ok(())) => {
                        self.settle(&owner, peer_id, &msg.msg_id, MessageStatus::Delivered)
                            .await;
                    }
                    Ok(Err(_)) => {
                        // 补发途中断链：本条保持 queued，retire_link 已摘链，唤醒重连补发。
                        self.settle(&owner, peer_id, &msg.msg_id, MessageStatus::Queued)
                            .await;
                        self.emit_link_lost(peer_id);
                        return Ok(());
                    }
                    Err(_) => {
                        self.pending.lock().await.remove(&msg.msg_id);
                        // 超时：保持 queued 下次再试，但把可疑死链摘掉并触发重连。
                        let (removed_current, _) = self.retire_link(peer_id, &link.writer).await;
                        self.settle(&owner, peer_id, &msg.msg_id, MessageStatus::Queued)
                            .await;
                        if removed_current {
                            self.emit_link_lost(peer_id);
                        }
                        return Ok(());
                    }
                }
            }
        }
    }

    /// 落库并广播状态变化。
    async fn settle(&self, owner: &str, peer_id: &str, msg_id: &str, status: MessageStatus) {
        if let Some(store) = self.store().await {
            if let Err(err) = store.mark_status(owner, msg_id, status).await {
                eprintln!("[cheers] 状态落库失败（{msg_id}）：{err}");
            }
        }

        self.emit_status(peer_id, msg_id, status);
    }

    fn emit_status(&self, peer_id: &str, msg_id: &str, status: MessageStatus) {
        let _ = self.events.send(MsgEvent::Status {
            peer_id: peer_id.to_owned(),
            msg_id: msg_id.to_owned(),
            status,
        });
    }

    // -----------------------------------------------------------------------
    // 文件传输（T4.2–T4.3）
    // -----------------------------------------------------------------------

    /// 发起一次文件传输。
    ///
    /// 本方法只负责「校验 → 落库 → 发 `OFFER`」，之后的等表态、传块、收尾
    /// 都在 [`Self::run_outgoing_transfer`] 后台任务里——命令层不能等传完才返回，
    /// 否则 20 MB 的文件会把界面卡在"发送按钮转圈"上。
    pub async fn send_file(
        &self,
        peer_id: &str,
        path: &str,
        burn: bool,
    ) -> Result<SendFileStart, SendFileError> {
        let owner = self.owner_id().await.ok_or(SendFileError::NotLoggedIn)?;
        let store = self
            .store()
            .await
            .ok_or_else(|| SendFileError::Storage("本地库不可用".to_owned()))?;
        let link = self
            .links
            .lock()
            .await
            .get(peer_id)
            .cloned()
            .ok_or(SendFileError::PeerOffline)?;

        let source = PathBuf::from(path);
        let meta = tokio::fs::metadata(&source)
            .await
            .map_err(|_| SendFileError::NotFound)?;
        if !meta.is_file() {
            return Err(SendFileError::NotFound);
        }

        let size = meta.len();
        if size > MAX_FILE_SIZE {
            return Err(SendFileError::TooLarge {
                size,
                max: MAX_FILE_SIZE,
            });
        }

        let raw_name = source
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or_default();
        if raw_name.is_empty() {
            return Err(SendFileError::InvalidName);
        }
        let name = sanitize_file_name(raw_name);

        let digest = sha256_of_file(&source)
            .await
            .map_err(|err| SendFileError::Io(err.to_string()))?;
        let sha_hex = digest_hex(&digest);
        let msg_type = if is_image_name(&name) {
            "image"
        } else {
            "file"
        };

        // 闪照：每条消息一把新 key + 一个随机 iv 前缀（protocol §8.1）。
        // key 随 OFFER 明文下发（链路已 TLS），不额外做密钥交换——
        // 目的只是"磁盘上不留明文"，见 crypto.rs 头部的边界说明。
        let burn_cipher = burn.then(|| BurnCipher {
            key: crypto::generate_key(),
            iv: crypto::generate_iv(),
        });

        // fileId 进程内唯一：与所有在途表的键比对，冲突就换一个
        //（u32 随机空间 43 亿，重试 8 次后仍撞的概率约等于 0）。
        let file_id = {
            let mut id = new_file_id();
            for _ in 0..8 {
                let key = (peer_id.to_owned(), id);
                let busy = self.transfers.lock().await.contains_key(&key)
                    || self.incoming.lock().await.contains_key(&key)
                    || self.receiving.lock().await.contains_key(&key);
                if !busy {
                    break;
                }
                id = new_file_id();
            }
            id
        };

        let msg_id = uuid::Uuid::new_v4().to_string();
        let ts = now_millis();

        // 先落库再发帧（本层铁律 1）。文件消息的 `status` 同样走 sending：
        // 它的"送达"由 FILE_ACCEPT 确认，与文本的 ACK 语义对齐。
        let stored = StoredMessage {
            msg_id: msg_id.clone(),
            conv_id: peer_id.to_owned(),
            direction: "out".to_owned(),
            content: String::new(),
            ts,
            status: MessageStatus::Sending.as_str().to_owned(),
            msg_type: msg_type.to_owned(),
            file_meta: Some(FileMeta {
                name: name.clone(),
                size,
                sha256: sha_hex.clone(),
                chunk_size: CHUNK_SIZE as u32,
                file_id,
                state: crate::net::file::FileState::Offered.as_str().to_owned(),
                reason: None,
                transferred: 0,
                local_path: Some(path.to_owned()),
            }),
            // 发送方只留 key/iv 与"这是闪照"的标记：它的源文件是用户自己的，
            // 但气泡要显示成"闪照 · 已发送（不可查看）"。
            burn_meta: burn_cipher.map(|cipher| BurnMeta {
                burned_at: None,
                reveal_sec: None,
                enc: Some(EncBlob {
                    alg: BURN_ALG.to_owned(),
                    cipher: None,
                    key: crypto::to_base64(&cipher.key),
                    iv: crypto::to_base64(&cipher.iv),
                    len: 0,
                }),
            }),
        };

        store
            .insert_message(&owner, &stored)
            .await
            .map_err(|err| SendFileError::Storage(err.to_string()))?;
        let preview = if burn {
            BURN_PREVIEW.to_owned()
        } else {
            file_preview(&name, msg_type)
        };
        let _ = store
            .touch_conversation(&owner, peer_id, ts, &preview, 0)
            .await;

        let key = (peer_id.to_owned(), file_id);
        let (reply_tx, reply_rx) = oneshot::channel();
        self.file_waiters.lock().await.insert(key.clone(), reply_tx);

        // 先登记再发 OFFER（见字段注释）：登记慢半拍，对方的快手指
        // 就会把 ACCEPT 发进一个不存在的通道里。
        let transfer = Arc::new(ActiveTransfer {
            msg_id: msg_id.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
            cancel_reason: std::sync::Mutex::new(None),
        });
        self.transfers
            .lock()
            .await
            .insert(key, Arc::clone(&transfer));

        let offer = P2pMsg::FileOffer(FileOffer {
            file_id,
            name: name.clone(),
            size,
            sha256: sha_hex.clone(),
            chunk_size: CHUNK_SIZE as u32,
            burn: burn.then_some(true),
            aes_key: burn_cipher.map(|cipher| crypto::to_base64(&cipher.key)),
            iv: burn_cipher.map(|cipher| crypto::to_base64(&cipher.iv)),
        });

        if link.writer.lock().await.send(&offer).await.is_err() {
            self.cleanup_transfer(&owner, peer_id, &transfer, file_id, "io_error")
                .await;
            return Err(SendFileError::ConnectionLost);
        }

        let hub = self.clone();
        let peer = peer_id.to_owned();
        let task_msg_id = msg_id.clone();
        let task_path = source.clone();
        let task_name = name.clone();
        let task_sha = sha_hex.clone();
        let task_writer = Arc::clone(&link.writer);
        tokio::spawn(async move {
            hub.run_outgoing_transfer(
                peer,
                file_id,
                task_msg_id,
                task_path,
                size,
                task_sha,
                task_name,
                task_writer,
                reply_rx,
                transfer,
                burn_cipher,
            )
            .await;
        });

        Ok(SendFileStart {
            msg_id,
            file_id,
            total: size,
            msg_type: msg_type.to_owned(),
        })
    }

    /// 后台任务：等 `ACCEPT` → 逐块发送 → `DONE`。
    ///
    /// 块循环的三条铁律见模块注释。速率取"距上次事件"的窗口而不是全程平均：
    /// 全程平均在传完后会突然跳变，用户看到的是假数字。
    #[allow(clippy::too_many_arguments)]
    async fn run_outgoing_transfer(
        self,
        peer_id: String,
        file_id: u32,
        msg_id: String,
        path: PathBuf,
        size: u64,
        sha_hex: String,
        name: String,
        writer: Arc<Mutex<P2pWriter>>,
        reply_rx: oneshot::Receiver<FileReply>,
        transfer: Arc<ActiveTransfer>,
        burn_cipher: Option<BurnCipher>,
    ) {
        let owner = self.owner_id().await;
        let store = self.store().await;

        // 闪照：从第一块开始就加密。`SealSession` 会拒绝跳号的 seq，
        // 所以 nonce 重用在发送侧是结构性避免的，不靠调用方自觉。
        let mut seal = match burn_cipher {
            Some(cipher) => match crypto::SealSession::new(&cipher.key, &cipher.iv) {
                Ok(seal) => Some(seal),
                Err(err) => {
                    eprintln!("[cheers] 闪照加密会话创建失败：{err}");
                    self.settle_outgoing(
                        &owner,
                        &store,
                        &peer_id,
                        &msg_id,
                        file_id,
                        crate::net::file::FileState::Failed,
                        Some("io_error"),
                    )
                    .await;
                    self.unregister(&peer_id, file_id, &transfer).await;
                    return;
                }
            },
            None => None,
        };

        // ---- 等 ACCEPT（60 秒，协议 §4.3）----
        let reply = tokio::select! {
            r = reply_rx => r.ok(),
            _ = tokio::time::sleep(OFFER_TIMEOUT) => {
                // 超时要告诉对端：它的卡片还停在「接收 / 拒绝」，不知道这头已经放弃。
                let error = P2pMsg::FileError(FileError {
                    file_id,
                    reason: "timeout".to_owned(),
                });
                let _ = writer.lock().await.send(&error).await;
                self.settle_outgoing(&owner, &store, &peer_id, &msg_id, file_id,
                    crate::net::file::FileState::Failed, Some("timeout")).await;
                self.unregister(&peer_id, file_id, &transfer).await;
                return;
            }
        };

        let Some(reply) = reply else {
            // 通道关闭 = 取消命令已代为表态（cancel_file 会把 canceled 塞回来）。
            // 这里按取消收尾，避免双重落库。
            self.settle_outgoing(
                &owner,
                &store,
                &peer_id,
                &msg_id,
                file_id,
                crate::net::file::FileState::Canceled,
                Some("canceled"),
            )
            .await;
            self.unregister(&peer_id, file_id, &transfer).await;
            return;
        };

        match reply {
            FileReply::Rejected(reason) => {
                // 拒绝是对端主动发的帧，它自己知道结果，不用回 FILE_ERROR。
                self.settle_outgoing(
                    &owner,
                    &store,
                    &peer_id,
                    &msg_id,
                    file_id,
                    crate::net::file::FileState::Rejected,
                    Some(&reason),
                )
                .await;
                self.unregister(&peer_id, file_id, &transfer).await;
                return;
            }
            FileReply::Error(reason) => {
                let state = if reason == "canceled" {
                    crate::net::file::FileState::Canceled
                } else {
                    crate::net::file::FileState::Failed
                };
                // 本端取消（cancel_file 塞回的 canceled）对端并不知道，必须告诉它；
                // 对端自己报的错再回显一次也无害（它那头没有在途传输，会静默忽略）。
                let error = P2pMsg::FileError(FileError {
                    file_id,
                    reason: reason.clone(),
                });
                let _ = writer.lock().await.send(&error).await;
                self.settle_outgoing(
                    &owner,
                    &store,
                    &peer_id,
                    &msg_id,
                    file_id,
                    state,
                    Some(&reason),
                )
                .await;
                self.unregister(&peer_id, file_id, &transfer).await;
                return;
            }
            FileReply::Accepted => {}
        }

        // 对方同意 → 消息算"送达"（传输成败是另一件事，走 fileMeta.state）。
        if let (Some(owner), Some(store)) = (&owner, &store) {
            let _ = store
                .mark_status(owner, &msg_id, MessageStatus::Delivered)
                .await;
            self.emit_status(&peer_id, &msg_id, MessageStatus::Delivered);
            let _ = store
                .update_file_state(
                    owner,
                    &msg_id,
                    crate::net::file::FileState::Transferring.as_str(),
                    None,
                    None,
                    None,
                )
                .await;
        }
        self.emit_file_state(
            &peer_id,
            &msg_id,
            file_id,
            crate::net::file::FileState::Transferring.as_str(),
            None,
        );

        // ---- 逐块发送 ----
        let mut file = match tokio::fs::File::open(&path).await {
            Ok(file) => file,
            Err(err) => {
                self.settle_outgoing(
                    &owner,
                    &store,
                    &peer_id,
                    &msg_id,
                    file_id,
                    crate::net::file::FileState::Failed,
                    Some("io_error"),
                )
                .await;
                eprintln!("[cheers] 打开源文件失败（{name}）：{err}");
                self.unregister(&peer_id, file_id, &transfer).await;
                return;
            }
        };

        let mut buffer = vec![0u8; CHUNK_SIZE];
        let mut seq: u32 = 0;
        let mut transferred: u64 = 0;
        let mut last_event = Instant::now() - EVENT_MIN_INTERVAL;
        let mut last_event_transferred: u64 = 0;
        let mut failure: Option<(&'static str, Option<String>)> = None;

        loop {
            // 取消/断线检查在**块边界**：64 KiB 一块的发送耗时亚毫秒级，
            // 界面取消的延迟体感为零；跨块持锁才是要避免的事。
            if let Some(reason) = transfer.take_cancel_reason() {
                failure = Some((reason, None));
                break;
            }

            let read = match file.read(&mut buffer).await {
                Ok(0) => break, // 读完了
                Ok(read) => read,
                Err(err) => {
                    eprintln!("[cheers] 读源文件失败（{name}）：{err}");
                    failure = Some(("io_error", None));
                    break;
                }
            };

            // 闪照：把这一块明文加密后再上路。`seq` 就是密文的 nonce 后半段，
            // 与接收方的解密序号天然一致（协议 §8.1）。
            //
            // 密文按块分配（64 KiB 一块）：传 20 MB 也只有 320 次分配，
            // 相对网络与磁盘可以忽略；换成一个复用缓冲会让借用关系绕起来。
            let sealed = match seal.as_mut() {
                Some(seal) => match seal.seal(seq, &buffer[..read]) {
                    Ok(sealed) => Some(sealed),
                    Err(err) => {
                        eprintln!("[cheers] 闪照分块加密失败（seq={seq}）：{err}");
                        failure = Some(("io_error", None));
                        break;
                    }
                },
                None => None,
            };
            let payload: &[u8] = sealed.as_deref().unwrap_or(&buffer[..read]);

            let mut body = Vec::with_capacity(FileChunkHeader::LEN + payload.len());
            body.extend_from_slice(&FileChunkHeader { file_id, seq }.encode());
            body.extend_from_slice(payload);

            if writer
                .lock()
                .await
                .send_raw(FILE_CHUNK, &body)
                .await
                .is_err()
            {
                failure = Some(("io_error", None));
                break;
            }

            seq += 1;
            transferred += read as u64;

            // 进度节流（协议口径 100ms / 1%）：3200 块逐块推事件会把 WebView 打满。
            let now = Instant::now();
            let step = (transferred - last_event_transferred) as f64 / size.max(1) as f64;
            if now.duration_since(last_event) >= EVENT_MIN_INTERVAL || step >= EVENT_MIN_STEP {
                let elapsed = now.duration_since(last_event).as_secs_f64().max(0.001);
                let bps = ((transferred - last_event_transferred) as f64 / elapsed) as u64;
                let _ = self.events.send(MsgEvent::FileProgress {
                    peer_id: peer_id.clone(),
                    msg_id: msg_id.clone(),
                    file_id,
                    transferred,
                    total: size,
                    bps,
                });
                last_event = now;
                last_event_transferred = transferred;
            }
        }

        if let Some((reason, _)) = failure {
            // 主动取消要对端知道（它也要清状态）；断线则发不出去，静默即可。
            let state = if reason == "canceled" {
                crate::net::file::FileState::Canceled
            } else {
                crate::net::file::FileState::Failed
            };
            let error = P2pMsg::FileError(FileError {
                file_id,
                reason: reason.to_owned(),
            });
            let _ = writer.lock().await.send(&error).await;
            self.settle_outgoing(
                &owner,
                &store,
                &peer_id,
                &msg_id,
                file_id,
                state,
                Some(reason),
            )
            .await;
            self.unregister(&peer_id, file_id, &transfer).await;
            return;
        }

        // ---- DONE：含义是"我发完了"，成败由接收方校验决定（协议 §4.3）----
        let done = P2pMsg::FileDone(FileDone {
            file_id,
            sha256: sha_hex.clone(),
        });
        if writer.lock().await.send(&done).await.is_err() {
            self.settle_outgoing(
                &owner,
                &store,
                &peer_id,
                &msg_id,
                file_id,
                crate::net::file::FileState::Failed,
                Some("io_error"),
            )
            .await;
            self.unregister(&peer_id, file_id, &transfer).await;
            return;
        }

        // 发送方的"完成"是乐观态：块与 DONE 都发出去了，成败最终由接收方校验决定。
        // 若接收方随后回 FILE_ERROR，此刻在途表已摘除，内存里扑空——
        // 由 handle_file_error 的库里兜底按 fileId 把这条消息改回 failed。
        self.settle_outgoing(
            &owner,
            &store,
            &peer_id,
            &msg_id,
            file_id,
            crate::net::file::FileState::Done,
            None,
        )
        .await;
        if let (Some(owner), Some(store)) = (&owner, &store) {
            let _ = store
                .upsert_file(
                    owner,
                    &FileCacheRecord {
                        file_id,
                        name,
                        size,
                        sha256: sha_hex,
                        local_path: path.to_string_lossy().to_string(),
                        direction: "out".to_owned(),
                        state: "done".to_owned(),
                        ts: now_millis(),
                    },
                )
                .await;
        }
        self.unregister(&peer_id, file_id, &transfer).await;
    }

    /// 接收方同意：登记写盘上下文，回 `FILE_ACCEPT`。
    pub async fn accept_file(&self, peer_id: &str, file_id: u32) -> Result<(), String> {
        let owner = self.owner_id().await.ok_or("尚未登录")?;
        let store = self.store().await.ok_or("本地库不可用")?;
        let link = self
            .links
            .lock()
            .await
            .get(peer_id)
            .cloned()
            .ok_or("连接已断开")?;

        let key = (peer_id.to_owned(), file_id);
        let Some(offer) = self.incoming.lock().await.remove(&key) else {
            return Err("该文件已失效（发送方可能已取消或超时）".to_owned());
        };

        // `.part` 与正式文件同目录（同一文件系统内 rename 才是原子的）：
        // 普通文件 `<files_dir>/<sha16>/<名字>.part`；
        // 闪照 `<files_dir>/<sha16>/<sha16>.part` —— 半截的是密文，
        // 文件名里不该出现用户的原文件名（"截图.png.part" 本身就泄露了内容性质）。
        let sha_prefix = &offer.sha256[..16.min(offer.sha256.len())];
        let dir = crate::config::files_dir().join(sha_prefix);
        let part_path = if offer.burn.is_some() {
            dir.join(format!("{sha_prefix}.part"))
        } else {
            dir.join(format!("{}.part", offer.name))
        };

        // 本地准备失败（建目录 / 建 .part）不能只是返回错误：对端还在等 ACCEPT，
        // 它要等满 60 秒才知道白等一场。直接回 FILE_ERROR，卡片立刻落地。
        let prepared = std::fs::create_dir_all(&dir).and_then(|()| {
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&part_path)
        });

        let file = match prepared {
            Ok(file) => file,
            Err(err) => {
                eprintln!("[cheers] 准备接收目录失败（{}）：{err}", offer.name);
                if let Some(link) = self.links.lock().await.get(peer_id).cloned() {
                    let error = P2pMsg::FileError(FileError {
                        file_id,
                        reason: "io_error".to_owned(),
                    });
                    let _ = link.writer.lock().await.send(&error).await;
                }
                self.finish_inbound(
                    peer_id,
                    &offer.msg_id,
                    file_id,
                    crate::net::file::FileState::Failed,
                    Some("io_error"),
                    None,
                )
                .await;
                return Err(format!("创建临时文件失败：{err}"));
            }
        };

        let ctx = RecvContext {
            msg_id: offer.msg_id.clone(),
            file,
            expected_seq: 0,
            sha: ring::digest::Context::new(&ring::digest::SHA256),
            transferred: 0,
            gap: false,
            cancel: Arc::new(AtomicBool::new(false)),
            cancel_reason: std::sync::Mutex::new(None),
            last_event: Instant::now() - EVENT_MIN_INTERVAL,
            last_event_transferred: 0,
            part_path,
            name: offer.name.clone(),
            size: offer.size,
            expected_sha: offer.sha256.clone(),
            burn: offer.burn,
        };

        // **先登记上下文，再回 ACCEPT**（T4.11 三端验收抓到的真实竞态）。
        //
        // 反过来的顺序看起来"更正常"（先答应再准备），但 ACCEPT 一发出，对端就会
        // 立刻开始推块——64 KiB 一块、回环上几毫秒就能推好几块。那几块到达时
        // 本端还没有上下文，会被判成"未接受就收到块"直接丢弃并回 `protocol_violation`，
        // 于是整条传输必然校验失败。这个窗口很小，小到之前几十次测试都撞不上；
        // 一旦撞上，症状是"文件传完了却校验失败"，最难往竞态上想。
        self.receiving.lock().await.insert(key.clone(), ctx);

        let accept = P2pMsg::FileAccept(FileAccept { file_id });
        if link.writer.lock().await.send(&accept).await.is_err() {
            // 回执发不出去 = 连接死了：撤掉刚登记的上下文，别留一个永远等不到块的幽灵。
            if let Some(ctx) = self.receiving.lock().await.remove(&key) {
                let _ = std::fs::remove_file(&ctx.part_path);
            }
            let _ = store
                .update_file_state(
                    &owner,
                    &offer.msg_id,
                    crate::net::file::FileState::Failed.as_str(),
                    Some("io_error"),
                    None,
                    None,
                )
                .await;
            self.emit_file_state(
                peer_id,
                &offer.msg_id,
                file_id,
                crate::net::file::FileState::Failed.as_str(),
                Some("io_error"),
            );
            return Err("连接已断开".to_owned());
        }

        let _ = store
            .update_file_state(
                &owner,
                &offer.msg_id,
                crate::net::file::FileState::Transferring.as_str(),
                None,
                None,
                None,
            )
            .await;
        self.emit_file_state(
            peer_id,
            &offer.msg_id,
            file_id,
            crate::net::file::FileState::Transferring.as_str(),
            None,
        );
        Ok(())
    }

    /// 接收方拒绝。`reason` 是给发送方看的说明文案。
    pub async fn reject_file(
        &self,
        peer_id: &str,
        file_id: u32,
        reason: &str,
    ) -> Result<(), String> {
        let owner = self.owner_id().await.ok_or("尚未登录")?;
        let store = self.store().await.ok_or("本地库不可用")?;
        let link = self
            .links
            .lock()
            .await
            .get(peer_id)
            .cloned()
            .ok_or("连接已断开")?;

        let key = (peer_id.to_owned(), file_id);
        let Some(offer) = self.incoming.lock().await.remove(&key) else {
            return Err("该文件已失效".to_owned());
        };

        let reject = P2pMsg::FileReject(FileReject {
            file_id,
            reason: reason.to_owned(),
        });
        let _ = link.writer.lock().await.send(&reject).await;

        let _ = store
            .update_file_state(
                &owner,
                &offer.msg_id,
                crate::net::file::FileState::Rejected.as_str(),
                None,
                None,
                None,
            )
            .await;
        self.emit_file_state(
            peer_id,
            &offer.msg_id,
            file_id,
            crate::net::file::FileState::Rejected.as_str(),
            None,
        );
        Ok(())
    }

    /// 取消一条传输（发送方或接收方均可）。返回是否找到在途传输。
    pub async fn cancel_file(&self, peer_id: &str, file_id: u32) -> bool {
        let key = (peer_id.to_owned(), file_id);

        // 发送侧：置取消原因；等 OFFER 表态的任务会被提前唤醒，
        // 传块中的任务在下一个块边界退出并发 FILE_ERROR{canceled}。
        if let Some(transfer) = self.transfers.lock().await.get(&key) {
            transfer.request_cancel("canceled");
            // OFFER 等待阶段没有循环可退，直接把等待者叫醒。
            if let Some(reply) = self.file_waiters.lock().await.remove(&key) {
                let _ = reply.send(FileReply::Error("canceled".to_owned()));
            }
            return true;
        }

        // 接收侧：置取消原因；块处理循环在下一个块（或超时的块间隔）里清理。
        // 这里同时把墓碑登记上，避免迟到的块被判成协议违规。
        if let Some(ctx) = self.receiving.lock().await.get(&key) {
            ctx.request_cancel("canceled");
            return true;
        }

        false
    }

    /// 收到对端发来的 `FILE_OFFER`：复核 → 落库 → 登记提议 → 上屏。
    async fn handle_file_offer(
        &self,
        peer_id: &str,
        offer: FileOffer,
        writer: &Arc<Mutex<P2pWriter>>,
    ) {
        let key = (peer_id.to_owned(), offer.file_id);

        let reject = |reason: &str| -> FileError {
            FileError {
                file_id: offer.file_id,
                reason: reason.to_owned(),
            }
        };

        // 尺寸与块大小以**本端**上限为准：对端可能是改过的客户端。
        if offer.size > MAX_FILE_SIZE {
            let _ = writer
                .lock()
                .await
                .send(&P2pMsg::FileError(reject("file_too_large")))
                .await;
            return;
        }
        if offer.chunk_size != CHUNK_SIZE as u32 {
            let _ = writer
                .lock()
                .await
                .send(&P2pMsg::FileError(reject("protocol_violation")))
                .await;
            return;
        }
        // 闪照：`burn=true` 必须同时带 key/iv；带了 key 却不标 burn 也是协议违规。
        // 两种残缺组合都直接拒收——"半加密"的文件收下来既不能看也不能验，
        // 而静默当普通文件收会让界面显示一张永远打不开的图。
        let burn_cipher = if offer.burn == Some(true) {
            match burn_cipher_of(&offer) {
                Ok(cipher) => Some(cipher),
                Err(reason) => {
                    let _ = writer
                        .lock()
                        .await
                        .send(&P2pMsg::FileError(reject(reason)))
                        .await;
                    return;
                }
            }
        } else if offer.aes_key.is_some() || offer.iv.is_some() {
            let _ = writer
                .lock()
                .await
                .send(&P2pMsg::FileError(reject("protocol_violation")))
                .await;
            return;
        } else {
            None
        };

        // 重复提议（同 key 在途）：静默丢弃，不重复落库。
        if self.transfers.lock().await.contains_key(&key)
            || self.receiving.lock().await.contains_key(&key)
            || self.incoming.lock().await.contains_key(&key)
        {
            return;
        }

        let Some(owner) = self.owner_id().await else {
            let _ = writer
                .lock()
                .await
                .send(&P2pMsg::FileError(reject("io_error")))
                .await;
            return;
        };
        let Some(store) = self.store().await else {
            // 没有本地库就没有"收下的东西"可言：宁可拒收，不假装接住。
            let _ = writer
                .lock()
                .await
                .send(&P2pMsg::FileError(reject("io_error")))
                .await;
            return;
        };

        let name = sanitize_file_name(&offer.name);
        let msg_type = if is_image_name(&name) {
            "image"
        } else {
            "file"
        };
        let ts = now_millis();
        let msg_id = uuid::Uuid::new_v4().to_string();

        let stored = StoredMessage {
            msg_id: msg_id.clone(),
            conv_id: peer_id.to_owned(),
            direction: "in".to_owned(),
            content: String::new(),
            ts,
            // 提议本身已经收到了；传输成败在 fileMeta 里另说。
            status: MessageStatus::Delivered.as_str().to_owned(),
            msg_type: msg_type.to_owned(),
            file_meta: Some(FileMeta {
                name: name.clone(),
                size: offer.size,
                sha256: offer.sha256.clone(),
                chunk_size: offer.chunk_size,
                file_id: offer.file_id,
                state: crate::net::file::FileState::Offered.as_str().to_owned(),
                reason: None,
                transferred: 0,
                local_path: None,
            }),
            // 接收方拿到的是 key/iv，密文还在路上（`cipher` 为空）。
            // 真正能解开的条件由 `reveal_burn_image` 校验。
            burn_meta: burn_cipher.map(|cipher| BurnMeta {
                burned_at: None,
                reveal_sec: None,
                enc: Some(EncBlob {
                    alg: BURN_ALG.to_owned(),
                    cipher: None,
                    key: crypto::to_base64(&cipher.key),
                    iv: crypto::to_base64(&cipher.iv),
                    len: 0,
                }),
            }),
        };

        match store.insert_message(&owner, &stored).await {
            // false = 对端重发了同一提议：不重复上屏。
            Ok(false) => return,
            Ok(true) => {
                let preview = if burn_cipher.is_some() {
                    BURN_PREVIEW.to_owned()
                } else {
                    file_preview(&name, msg_type)
                };
                let _ = store
                    .touch_conversation(&owner, peer_id, ts, &preview, 1)
                    .await;
                let _ = self.events.send(MsgEvent::New {
                    peer_id: peer_id.to_owned(),
                    message: Box::new(stored),
                });
            }
            Err(err) => {
                // 落不了库就没法记录这个提议：按 I/O 错误拒收，让对端也停表。
                eprintln!("[cheers] 文件提议落库失败（{peer_id}）：{err}");
                let _ = writer
                    .lock()
                    .await
                    .send(&P2pMsg::FileError(reject("io_error")))
                    .await;
                return;
            }
        }

        self.incoming.lock().await.insert(
            key,
            IncomingOffer {
                msg_id,
                name,
                size: offer.size,
                sha256: offer.sha256,
                burn: burn_cipher,
            },
        );
    }

    /// 收到一个文件块。写盘、哈希、进度全部在这里。
    async fn handle_inbound_chunk(&self, peer_id: &str, header: FileChunkHeader, data: Vec<u8>) {
        let key = (peer_id.to_owned(), header.file_id);

        let mut ctxs = self.receiving.lock().await;
        let Some(ctx) = ctxs.get_mut(&key) else {
            drop(ctxs);

            // 取消墓碑：迟到的块静默丢弃（取消是本端主动行为，别回错误吓对端）。
            if self.canceled_keys.lock().await.contains(&key) {
                return;
            }

            // 未接受就收到块 = 协议违规（协议 §4.3）。
            // 不"先收着"：那是给了对方一条不点接收也能写盘的通道。
            if let Some(link) = self.links.lock().await.get(peer_id).cloned() {
                let error = P2pMsg::FileError(FileError {
                    file_id: header.file_id,
                    reason: "protocol_violation".to_owned(),
                });
                let _ = link.writer.lock().await.send(&error).await;
            }
            return;
        };

        // 取消检查：本端点了取消，就地清理（对端回 FILE_ERROR 后它也停表）。
        if let Some(reason) = ctx.take_cancel_reason() {
            let msg_id = ctx.msg_id.clone();
            let part = ctx.part_path.clone();
            let file_id = header.file_id;
            ctxs.remove(&key);
            drop(ctxs);
            self.canceled_keys.lock().await.insert(key.clone());

            let _ = std::fs::remove_file(&part);
            self.finish_inbound(
                peer_id,
                &msg_id,
                file_id,
                crate::net::file::FileState::Canceled,
                Some(reason),
                None,
            )
            .await;
            if let Some(link) = self.links.lock().await.get(peer_id).cloned() {
                let error = P2pMsg::FileError(FileError {
                    file_id,
                    reason: reason.to_owned(),
                });
                let _ = link.writer.lock().await.send(&error).await;
            }
            return;
        }

        // 块超长：改过的客户端才会发，按协议违规断这条传输。
        // 闪照的密文块 = 明文块 + 16 字节 tag，上限要一起放宽。
        let max_block = match ctx.burn {
            Some(_) => CHUNK_SIZE + crypto::TAG_LEN,
            None => CHUNK_SIZE,
        };
        if data.len() > max_block {
            let msg_id = ctx.msg_id.clone();
            ctxs.remove(&key);
            drop(ctxs);
            self.fail_inbound(peer_id, &msg_id, header.file_id, "protocol_violation")
                .await;
            return;
        }

        // 只接受 `seq == 期望值`：乱序即 gap，DONE 时直接判失败（协议没有补块请求）。
        if header.seq != ctx.expected_seq {
            ctx.gap = true;
            eprintln!(
                "[cheers] 乱序块（{} 期望 {} 实际 {}），丢弃",
                ctx.name, ctx.expected_seq, header.seq
            );
            return;
        }

        // 闪照：先解出明文用于哈希校验，但**写盘的仍是密文**。
        // `sha256` 按明文算（protocol §8.1）——按密文算只能证明"没被改"，
        // 证明不了"解出来是不是原来那张图"。
        let mut decrypt_failed = false;
        let plain: Option<Vec<u8>> = match ctx.burn {
            Some(cipher) => match crypto::open_chunk(&cipher.key, &cipher.iv, header.seq, &data) {
                Ok(plain) => Some(plain),
                Err(err) => {
                    eprintln!(
                        "[cheers] 闪照解密失败（{} seq={}）：{err}",
                        ctx.name, header.seq
                    );
                    decrypt_failed = true;
                    None
                }
            },
            None => None,
        };

        // 解密失败的收尾放在借用结束之后：`ctxs.remove` 需要 `&mut ctxs`，
        // 而在 `match ctx.burn` 的表达式内部调用会与 `ctx` 的借用冲突。
        if decrypt_failed {
            let msg_id = ctx.msg_id.clone();
            let name = ctx.name.clone();
            ctxs.remove(&key);
            drop(ctxs);
            eprintln!("[cheers] 丢弃损坏的闪照（{name}）");
            // tag 不对就是密文坏了：不重试（重试还是坏的）。
            self.fail_inbound(peer_id, &msg_id, header.file_id, "decrypt_failed")
                .await;
            return;
        }

        let write_result = ctx.file.write_all(&data).and_then(|_| ctx.file.flush());
        if let Err(err) = write_result {
            let reason = if err.raw_os_error() == Some(112) {
                // ERROR_DISK_FULL：比笼统的 io_error 更能让人看懂该去删点什么。
                "disk_full"
            } else {
                "io_error"
            };
            let msg_id = ctx.msg_id.clone();
            ctxs.remove(&key);
            drop(ctxs);
            self.fail_inbound(peer_id, &msg_id, header.file_id, reason)
                .await;
            return;
        }

        ctx.sha.update(plain.as_deref().unwrap_or(&data));
        ctx.transferred += plain.as_deref().map_or(data.len(), |value| value.len()) as u64;
        ctx.expected_seq += 1;

        let now = Instant::now();
        let step = (ctx.transferred - ctx.last_event_transferred) as f64 / ctx.size.max(1) as f64;
        if now.duration_since(ctx.last_event) >= EVENT_MIN_INTERVAL || step >= EVENT_MIN_STEP {
            let elapsed = now.duration_since(ctx.last_event).as_secs_f64().max(0.001);
            let bps = ((ctx.transferred - ctx.last_event_transferred) as f64 / elapsed) as u64;
            let _ = self.events.send(MsgEvent::FileProgress {
                peer_id: peer_id.to_owned(),
                msg_id: ctx.msg_id.clone(),
                file_id: header.file_id,
                transferred: ctx.transferred,
                total: ctx.size,
                bps,
            });
            ctx.last_event = now;
            ctx.last_event_transferred = ctx.transferred;
        }
    }

    /// 收到 `FILE_DONE`：校验 → 转正 / 判失败。
    async fn handle_file_done(
        &self,
        peer_id: &str,
        done: FileDone,
        writer: &Arc<Mutex<P2pWriter>>,
    ) {
        let key = (peer_id.to_owned(), done.file_id);
        let Some(ctx) = self.receiving.lock().await.remove(&key) else {
            // 没有在途接收却收到 DONE：协议违规。
            let error = P2pMsg::FileError(FileError {
                file_id: done.file_id,
                reason: "protocol_violation".to_owned(),
            });
            let _ = writer.lock().await.send(&error).await;
            return;
        };

        let _ = ctx.file.sync_all();

        let blocks_ok = !ctx.gap;
        let hash_ok =
            ctx.expected_sha == done.sha256 && digest_hex(&ctx.sha.finish()) == ctx.expected_sha;

        let msg_id = ctx.msg_id.clone();
        let file_id = done.file_id;

        if !(blocks_ok && hash_ok) {
            let _ = std::fs::remove_file(&ctx.part_path);
            self.finish_inbound(
                peer_id,
                &msg_id,
                file_id,
                crate::net::file::FileState::Failed,
                Some("sha256_mismatch"),
                None,
            )
            .await;
            let error = P2pMsg::FileError(FileError {
                file_id,
                reason: "sha256_mismatch".to_owned(),
            });
            let _ = writer.lock().await.send(&error).await;
            return;
        }

        // 校验通过才改名转正。目标目录按 sha 前 16 位隔离：同名不同内容的文件
        // 互不覆盖（data-model §3.4）。
        let dir = ctx
            .part_path
            .parent()
            .expect(".part 必有父目录")
            .to_path_buf();
        // 闪照的落盘形态是**密文**：`<sha16>.burn`，永远不会出现明文文件名，
        // 也不会写明文（FR-B6）。普通文件保持原名。
        let final_path = if ctx.burn.is_some() {
            let prefix = &ctx.expected_sha[..16.min(ctx.expected_sha.len())];
            dir.join(format!("{prefix}.burn"))
        } else {
            dir.join(&ctx.name)
        };
        if let Err(err) = std::fs::rename(&ctx.part_path, &final_path) {
            eprintln!("[cheers] 文件转正失败（{}）：{err}", ctx.name);
            let _ = std::fs::remove_file(&ctx.part_path);
            self.fail_inbound(peer_id, &msg_id, file_id, "io_error")
                .await;
            return;
        }

        self.finish_inbound(
            peer_id,
            &msg_id,
            file_id,
            crate::net::file::FileState::Done,
            None,
            Some(final_path.to_string_lossy().to_string()),
        )
        .await;

        // file_cache 是"这个 fileId 最后落在哪"的索引（打开文件夹用），
        // 元数据从接收上下文里来，不编造。
        if let (Some(owner), Some(store)) = (self.owner_id().await, self.store().await) {
            let _ = store
                .upsert_file(
                    &owner,
                    &FileCacheRecord {
                        file_id,
                        name: ctx.name.clone(),
                        size: ctx.size,
                        sha256: ctx.expected_sha.clone(),
                        local_path: final_path.to_string_lossy().to_string(),
                        direction: "in".to_owned(),
                        state: "done".to_owned(),
                        ts: now_millis(),
                    },
                )
                .await;
        }
    }

    /// 对端发来 `FILE_ERROR`：表态阶段 → 唤醒等待者；传输阶段 → 双方各自收尾。
    async fn handle_file_error(&self, peer_id: &str, error: FileError) {
        let key = (peer_id.to_owned(), error.file_id);
        let reason = error.reason.clone();

        // 表态阶段：等待者直接拿结果。
        if let Some(reply) = self.file_waiters.lock().await.remove(&key) {
            let _ = reply.send(FileReply::Error(reason));
            return;
        }

        // 传输阶段（本端是发送方）：对端取消了或校验失败了。
        if let Some(transfer) = self.transfers.lock().await.remove(&key) {
            let state = if reason == "canceled" {
                crate::net::file::FileState::Canceled
            } else {
                crate::net::file::FileState::Failed
            };
            if let (Some(owner), Some(store)) = (self.owner_id().await, self.store().await) {
                let _ = store
                    .update_file_state(
                        &owner,
                        &transfer.msg_id,
                        state.as_str(),
                        Some(&reason),
                        None,
                        None,
                    )
                    .await;
            }
            self.emit_file_state(
                peer_id,
                &transfer.msg_id,
                error.file_id,
                state.as_str(),
                Some(&reason),
            );
            return;
        }

        // 传输阶段（本端是接收方）：对端主动报错（少见，通常是它出 IO 错）。
        if let Some(ctx) = self.receiving.lock().await.remove(&key) {
            let _ = std::fs::remove_file(&ctx.part_path);
            self.finish_inbound(
                peer_id,
                &ctx.msg_id,
                error.file_id,
                crate::net::file::FileState::Failed,
                Some(&reason),
                None,
            )
            .await;
            return;
        }

        // 表态阶段的接收提议：发送方取消 / 超时后，卡片不能永远挂在「接收 / 拒绝」。
        if let Some(offer) = self.incoming.lock().await.remove(&key) {
            let state = if reason == "canceled" {
                crate::net::file::FileState::Canceled
            } else {
                crate::net::file::FileState::Failed
            };
            self.finish_inbound(
                peer_id,
                &offer.msg_id,
                error.file_id,
                state,
                Some(&reason),
                None,
            )
            .await;
            return;
        }

        // 迟到的 FILE_ERROR：发送方在 FILE_DONE 后已按"乐观态 done"收尾并摘除
        // 在途表（发送循环），接收方校验失败回的 FILE_ERROR 在内存里扑空。
        // 回库里按 fileId 找这条出向消息，只有 done 才改回 failed——
        // canceled/failed 已是终态，别让一个迟到帧把状态改了又改。
        if reason != "canceled" {
            if let (Some(owner), Some(store)) = (self.owner_id().await, self.store().await) {
                if let Some(found) = store
                    .find_outgoing_file_msg(&owner, peer_id, error.file_id)
                    .await
                    .ok()
                    .flatten()
                {
                    if found.state == crate::net::file::FileState::Done.as_str() {
                        let _ = store
                            .update_file_state(
                                &owner,
                                &found.msg_id,
                                crate::net::file::FileState::Failed.as_str(),
                                Some(&reason),
                                None,
                                None,
                            )
                            .await;
                        self.emit_file_state(
                            peer_id,
                            &found.msg_id,
                            error.file_id,
                            crate::net::file::FileState::Failed.as_str(),
                            Some(&reason),
                        );
                    }
                }
            }
        }
    }

    /// 连接断开：这条连接上的所有在途传输作废。
    async fn fail_peer_transfers(&self, peer_id: &str) {
        let keys: Vec<(String, u32)> = self
            .transfers
            .lock()
            .await
            .keys()
            .filter(|(peer, _)| peer == peer_id)
            .cloned()
            .collect();

        for key in keys {
            if let Some(reply) = self.file_waiters.lock().await.remove(&key) {
                // 还在等表态：唤醒发送任务，让它按统一路径收尾。
                let _ = reply.send(FileReply::Error("io_error".to_owned()));
            }
            if let Some(transfer) = self.transfers.lock().await.remove(&key) {
                // 传块中：请求取消（原因 = 连接断开），循环退出时会按此收尾。
                transfer.request_cancel("io_error");
            }
        }

        let recv_keys: Vec<(String, u32)> = self
            .receiving
            .lock()
            .await
            .keys()
            .filter(|(peer, _)| peer == peer_id)
            .cloned()
            .collect();

        for key in recv_keys {
            if let Some(ctx) = self.receiving.lock().await.remove(&key) {
                let _ = std::fs::remove_file(&ctx.part_path);
                self.finish_inbound(
                    peer_id,
                    &ctx.msg_id,
                    key.1,
                    crate::net::file::FileState::Failed,
                    Some("io_error"),
                    None,
                )
                .await;
            }
        }

        // 未表态的提议：对方断线后无法再完成，按失败收尾，不让卡片永远挂在"接收/拒绝"。
        let offer_keys: Vec<(String, u32)> = self
            .incoming
            .lock()
            .await
            .keys()
            .filter(|(peer, _)| peer == peer_id)
            .cloned()
            .collect();
        for key in offer_keys {
            if let Some(offer) = self.incoming.lock().await.remove(&key) {
                self.finish_inbound(
                    peer_id,
                    &offer.msg_id,
                    key.1,
                    crate::net::file::FileState::Failed,
                    Some("io_error"),
                    None,
                )
                .await;
            }
        }
    }

    /// 发送侧统一收尾：落库 + 广播状态。
    #[allow(clippy::too_many_arguments)]
    async fn settle_outgoing(
        &self,
        owner: &Option<String>,
        store: &Option<LocalStore>,
        peer_id: &str,
        msg_id: &str,
        file_id: u32,
        state: crate::net::file::FileState,
        reason: Option<&str>,
    ) {
        if let (Some(owner), Some(store)) = (owner, store) {
            let _ = store
                .update_file_state(owner, msg_id, state.as_str(), reason, None, None)
                .await;
        }
        self.emit_file_state(peer_id, msg_id, file_id, state.as_str(), reason);
    }

    /// 接收侧统一收尾：落库（含最终路径）+ 广播。
    ///
    /// `file_cache` 的登记不在这里——它需要文件名/大小/哈希，只有 `FILE_DONE`
    /// 的上下文里才有，由 [`Self::handle_file_done`] 在校验通过后自己登记。
    async fn finish_inbound(
        &self,
        peer_id: &str,
        msg_id: &str,
        file_id: u32,
        state: crate::net::file::FileState,
        reason: Option<&str>,
        local_path: Option<String>,
    ) {
        if let (Some(owner), Some(store)) = (self.owner_id().await, self.store().await) {
            let _ = store
                .update_file_state(
                    &owner,
                    msg_id,
                    state.as_str(),
                    reason,
                    None,
                    local_path.as_deref(),
                )
                .await;
        }
        // 路径随事件一起走：界面要靠它立刻显示「打开文件夹」，不必等重开会话。
        self.emit_file_state_full(
            peer_id,
            msg_id,
            file_id,
            state.as_str(),
            reason,
            local_path.as_deref(),
        );
    }

    /// 接收侧失败收尾（删 `.part` + 落库 + 广播 + 回对端）。
    async fn fail_inbound(&self, peer_id: &str, msg_id: &str, file_id: u32, reason: &str) {
        self.emit_file_state(
            peer_id,
            msg_id,
            file_id,
            crate::net::file::FileState::Failed.as_str(),
            Some(reason),
        );
        if let (Some(owner), Some(store)) = (self.owner_id().await, self.store().await) {
            let _ = store
                .update_file_state(
                    &owner,
                    msg_id,
                    crate::net::file::FileState::Failed.as_str(),
                    Some(reason),
                    None,
                    None,
                )
                .await;
        }
    }

    /// 从在途表里摘除一条发送侧传输。
    async fn unregister(&self, peer_id: &str, file_id: u32, transfer: &Arc<ActiveTransfer>) {
        let mut transfers = self.transfers.lock().await;
        // 只摘"自己这条"：同一 fileId 可能已被新一轮传输顶替。
        if transfers
            .get(&(peer_id.to_owned(), file_id))
            .is_some_and(|current| Arc::ptr_eq(current, transfer))
        {
            transfers.remove(&(peer_id.to_owned(), file_id));
        }
        self.file_waiters
            .lock()
            .await
            .remove(&(peer_id.to_owned(), file_id));
    }

    /// 清理一条发起失败的传输（OFFER 都没发出去）。
    async fn cleanup_transfer(
        &self,
        owner: &str,
        peer_id: &str,
        transfer: &Arc<ActiveTransfer>,
        file_id: u32,
        reason: &str,
    ) {
        self.settle_outgoing(
            &Some(owner.to_owned()),
            &self.store().await,
            peer_id,
            &transfer.msg_id,
            file_id,
            crate::net::file::FileState::Failed,
            Some(reason),
        )
        .await;
        self.unregister(peer_id, file_id, transfer).await;
    }

    fn emit_file_state(
        &self,
        peer_id: &str,
        msg_id: &str,
        file_id: u32,
        state: &str,
        reason: Option<&str>,
    ) {
        self.emit_file_state_full(peer_id, msg_id, file_id, state, reason, None);
    }

    /// 带落盘路径的终态事件：只在"本端接收完成"时用（见 [`Self::finish_inbound`]）。
    fn emit_file_state_full(
        &self,
        peer_id: &str,
        msg_id: &str,
        file_id: u32,
        state: &str,
        reason: Option<&str>,
        local_path: Option<&str>,
    ) {
        let _ = self.events.send(MsgEvent::FileState {
            peer_id: peer_id.to_owned(),
            msg_id: msg_id.to_owned(),
            file_id,
            state: state.to_owned(),
            reason: reason.map(str::to_owned),
            local_path: local_path.map(str::to_owned),
        });
    }
}

/// 会话列表里的最后一条摘要（data-model §3.2 的 `lastPreview`）。
///
/// 截 40 字符并压平换行：列表每行只放得下一行字，把整段消息塞进摘要字段
/// 会让列表页每次加载都要传几 KB 无用文本。
/// 从 OFFER 里取出并校验闪照的 key / iv。
///
/// `Err` 里的字符串直接进 `FILE_ERROR.reason`，所以用协议里已有的枚举值
/// （`protocol_violation`），不发明新 reason。
fn burn_cipher_of(offer: &FileOffer) -> Result<BurnCipher, &'static str> {
    let key_b64 = offer.aes_key.as_deref().ok_or("protocol_violation")?;
    let iv_b64 = offer.iv.as_deref().ok_or("protocol_violation")?;

    let key = crypto::from_base64(key_b64).map_err(|_| "protocol_violation")?;
    let iv = crypto::from_base64(iv_b64).map_err(|_| "protocol_violation")?;

    if key.len() != crypto::KEY_LEN || iv.len() != crypto::IV_LEN {
        return Err("protocol_violation");
    }

    let mut key_bytes = [0u8; crypto::KEY_LEN];
    key_bytes.copy_from_slice(&key);
    let mut iv_bytes = [0u8; crypto::IV_LEN];
    iv_bytes.copy_from_slice(&iv);

    Ok(BurnCipher {
        key: key_bytes,
        iv: iv_bytes,
    })
}

/// 把一条收到的闪照明文就地加密成落库形态。
///
/// 单独抽出来是为了让 `handle_inbound` 的文本分支保持可读，并且让"加密失败就拒收"
/// 这条路径只写一次。返回 `BurnMeta` 里 `burned_at` 为空（还没看过）。
fn encrypt_incoming_text(
    plain: &str,
    reveal_sec: Option<u8>,
) -> Result<BurnMeta, crypto::CryptoError> {
    // 每条消息一把新 key：nonce 空间就永远不用考虑跨消息重用。
    let key = crypto::generate_key();
    let iv = crypto::generate_iv();

    let mut seal = crypto::SealSession::new(&key, &iv)?;
    let cipher = seal.seal_first(plain.as_bytes())?;

    Ok(BurnMeta {
        burned_at: None,
        // 发送方下发了就用它的，没下发才按同一公式补算（老客户端容错）。
        reveal_sec: Some(
            reveal_sec.unwrap_or_else(|| crypto::reveal_sec_for(plain.chars().count())),
        ),
        enc: Some(EncBlob {
            alg: BURN_ALG.to_owned(),
            cipher: Some(crypto::to_base64(&cipher)),
            key: crypto::to_base64(&key),
            iv: crypto::to_base64(&iv),
            // 遮罩按这个数铺块；`content` 是空的，没有别处能拿到它。
            len: plain.chars().count() as i64,
        }),
    })
}

fn preview_of(content: &str) -> String {
    let flat: String = content.chars().take(40).collect();
    flat.replace('\n', " ")
}

/// 当前毫秒时间戳。
fn now_millis() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64 / 1_000_000
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use super::*;
    use crate::net::p2p::{
        connect_peer, P2pEvent, P2pListener, PeerDirectory, PeerEndpointInfo, PeerResolver,
        ResolveError,
    };
    use peerline_protocol::identity::Identity;
    use peerline_protocol::msg::Bye;
    use std::future::Future;
    use std::pin::Pin;
    use tokio::sync::watch;

    struct NullResolver(Option<String>);

    impl PeerResolver for NullResolver {
        fn resolve<'a>(
            &'a self,
            _fingerprint: &'a str,
        ) -> Pin<Box<dyn Future<Output = crate::net::p2p::ResolveResult> + Send + 'a>> {
            let answer = self.0.clone();
            Box::pin(async move { Ok(answer) })
        }
    }

    struct FixedDir(PeerEndpointInfo);

    impl PeerDirectory for FixedDir {
        fn endpoint<'a>(
            &'a self,
            _user_id: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<Option<PeerEndpointInfo>, ResolveError>> + Send + 'a>>
        {
            let answer = Some(self.0.clone());
            Box::pin(async move { Ok(answer) })
        }
    }

    struct BobServer {
        dir: PeerEndpointInfo,
        events: mpsc::UnboundedReceiver<P2pEvent>,
        shutdown: watch::Sender<bool>,
        _dir: PathBuf,
    }

    impl Drop for BobServer {
        fn drop(&mut self) {
            let _ = self.shutdown.send(true);
            let _ = std::fs::remove_dir_all(&self._dir);
        }
    }

    async fn start_bob() -> BobServer {
        let path = std::env::temp_dir().join(format!("cheers-test-bob-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("建临时目录失败");
        let identity = Identity::load_or_create(&path).expect("生成身份失败");
        let listener = P2pListener::bind(
            identity,
            Arc::new(RwLock::new(Some(SelfProfile {
                user_id: "bob".to_owned(),
                nickname: "bob".to_owned(),
            }))),
        )
        .await
        .expect("监听失败");
        let endpoint = PeerEndpointInfo {
            ip: "127.0.0.1".to_owned(),
            port: listener.port(),
            fingerprint: listener.fingerprint().to_owned(),
        };
        let (events_tx, events) = mpsc::unbounded_channel();
        let (shutdown, shutdown_rx) = watch::channel(false);
        tokio::spawn(listener.run(
            Arc::new(NullResolver(Some("alice".to_owned()))),
            events_tx,
            shutdown_rx,
        ));
        BobServer {
            dir: endpoint,
            events,
            shutdown,
            _dir: path,
        }
    }

    /// 连一条到 `bob` 的 TLS 直连，并把对端 session 交还调用方持有。
    async fn connect_pair(bob: &mut BobServer) -> (P2pSession, P2pSession) {
        let path = std::env::temp_dir().join(format!("cheers-test-alice-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("建临时目录失败");
        let identity = Identity::load_or_create(&path).expect("生成身份失败");
        let local = SelfProfile {
            user_id: "alice".to_owned(),
            nickname: "alice".to_owned(),
        };
        let directory = FixedDir(bob.dir.clone());
        let connected = connect_peer(&directory, &identity, &local, "bob")
            .await
            .expect("直连失败");
        let _ = std::fs::remove_dir_all(&path);
        let event = timeout(Duration::from_secs(5), bob.events.recv())
            .await
            .expect("等对端 Ready 超时")
            .expect("对端事件通道关闭");
        let P2pEvent::Ready(peer_session) = event else {
            panic!("期望对端 Ready");
        };
        (connected, *peer_session)
    }

    fn bare_hub() -> (P2pHub, mpsc::UnboundedReceiver<MsgEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let hub = P2pHub::new(
            Arc::new(RwLock::new(Some(SelfProfile {
                user_id: "alice".to_owned(),
                nickname: "alice".to_owned(),
            }))),
            Arc::new(RwLock::new(None)),
            tx,
        );
        (hub, rx)
    }

    /// 带短周期心跳的 hub：默认的 30s/10s 让心跳用例变成慢测试，这里按毫秒注入（协议 §4.6）。
    fn hub_with_heartbeat(
        after: Duration,
        response_timeout: Duration,
        max_misses: u32,
    ) -> (P2pHub, mpsc::UnboundedReceiver<MsgEvent>) {
        let (mut hub, rx) = bare_hub();
        hub.heartbeat = HeartbeatConfig {
            after,
            response_timeout,
            max_misses,
        };
        (hub, rx)
    }

    async fn wait_pending(hub: &P2pHub, msg_id: &str) {
        timeout(Duration::from_secs(2), async {
            while !hub.pending.lock().await.contains_key(msg_id) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("消息未及时登记 ACK 等待");
    }

    #[tokio::test]
    async fn retire_link_按连接指针清理_不误删新链也不中止新链在途请求() {
        let (hub, _rx) = bare_hub();
        let mut bob = start_bob().await;

        let (alice1, bob1) = connect_pair(&mut bob).await;
        let (alice2, bob2) = connect_pair(&mut bob).await;
        let w1 = Arc::new(Mutex::new(alice1.split().1));
        let w2 = Arc::new(Mutex::new(alice2.split().1));

        let (tx1, mut rx1) = oneshot::channel();
        let (tx2, mut rx2) = oneshot::channel();
        let (tx3, mut rx3) = oneshot::channel();
        {
            let mut links = hub.links.lock().await;
            links.insert(
                "bob".to_owned(),
                LinkHandle {
                    writer: Arc::clone(&w1),
                    role: Role::Initiator,
                },
            );
            // 新连接 w2 顶替旧连接 w1。
            links.insert(
                "bob".to_owned(),
                LinkHandle {
                    writer: Arc::clone(&w2),
                    role: Role::Initiator,
                },
            );
            let mut pending = hub.pending.lock().await;
            pending.insert(
                "old-link".to_owned(),
                PendingAck {
                    peer_id: "bob".to_owned(),
                    writer: Arc::clone(&w1),
                    reply: tx1,
                },
            );
            pending.insert(
                "new-link".to_owned(),
                PendingAck {
                    peer_id: "bob".to_owned(),
                    writer: Arc::clone(&w2),
                    reply: tx2,
                },
            );
            pending.insert(
                "other-peer".to_owned(),
                PendingAck {
                    peer_id: "carol".to_owned(),
                    writer: Arc::clone(&w1),
                    reply: tx3,
                },
            );
        }

        // 旧链退出：不是池里的当前连接，只中止绑在 w1 上且属于 bob 的那一项。
        let (removed, aborted) = hub.retire_link("bob", &w1).await;
        assert!(!removed, "池里已是 w2，旧链退出不能返回 removed=true");
        assert_eq!(aborted, 1);
        assert!(hub.is_online("bob").await, "新连接必须还在池里");
        assert!(
            matches!(
                timeout(Duration::from_millis(100), &mut rx1).await,
                Ok(Err(_))
            ),
            "旧链上的等待者应立即收到通道关闭"
        );
        assert!(timeout(Duration::from_millis(50), &mut rx2).await.is_err());
        assert!(timeout(Duration::from_millis(50), &mut rx3).await.is_err());

        // 当前链退出：摘除池内连接并唤醒它自己的等待者。
        let (removed_now, aborted_now) = hub.retire_link("bob", &w2).await;
        assert!(removed_now);
        assert_eq!(aborted_now, 1);
        assert!(!hub.is_online("bob").await);
        assert!(matches!(
            timeout(Duration::from_millis(100), &mut rx2).await,
            Ok(Err(_))
        ));

        drop((bob1, bob2));
    }

    #[tokio::test]
    async fn 断链在途请求立即唤醒_普通文本退回queued_闪照保持failed() {
        let (hub, mut rx) = bare_hub();
        let mut bob = start_bob().await;

        // 1. 普通文本：已写入帧但还没 ACK 时把对端连接直接掐掉。
        let (alice1, bob1) = connect_pair(&mut bob).await;
        hub.attach(alice1).await;
        let send_hub = hub.clone();
        let task = tokio::spawn(async move {
            send_hub
                .send_text("bob", "断链时应回队", Some("m-normal".to_owned()), false)
                .await
        });
        wait_pending(&hub, "m-normal").await;
        let started = Instant::now();
        drop(bob1);
        let outcome = timeout(Duration::from_secs(3), task)
            .await
            .expect("断链后不能挂到 10s 超时才返回")
            .expect("发送任务不应 panic")
            .expect("send_text 返回错误");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "应在毫秒内被唤醒，实际 {:?}",
            started.elapsed()
        );
        assert!(
            matches!(outcome, SendOutcome::Queued { ref msg_id } if msg_id == "m-normal"),
            "普通文本断链应回队列，实际 {outcome:?}"
        );

        // 等所有由本次断链产生的事件进 channel，确认发过 LinkLost 与 Queued 状态。
        let mut saw_link_lost = false;
        let mut saw_queued = false;
        while let Ok(Some(event)) = timeout(Duration::from_millis(200), rx.recv()).await {
            match event {
                MsgEvent::LinkLost { .. } => saw_link_lost = true,
                MsgEvent::Status {
                    status: MessageStatus::Queued,
                    ..
                } => saw_queued = true,
                _ => {}
            }
        }
        assert!(saw_link_lost, "断链应广播 LinkLost 以触发主动重连");
        assert!(saw_queued, "普通文本断链应广播 queued 状态");

        // 2. 闪照：同样断链，但必须 failed（connection_lost），绝不转 queued。
        let (alice2, bob2) = connect_pair(&mut bob).await;
        hub.attach(alice2).await;
        let burn_hub = hub.clone();
        let burn_task = tokio::spawn(async move {
            burn_hub
                .send_text("bob", "闪照不排队", Some("m-burn".to_owned()), true)
                .await
        });
        wait_pending(&hub, "m-burn").await;
        drop(bob2);
        let burn_outcome = timeout(Duration::from_secs(3), burn_task)
            .await
            .expect("闪照断链也不应等满 10s")
            .expect("闪照任务不应 panic")
            .expect("send_text 返回错误");
        assert!(
            matches!(burn_outcome, SendOutcome::Failed { reason, .. } if reason == "connection_lost"),
            "闪照断链必须立即失败且不排队，实际 {burn_outcome:?}"
        );
    }

    #[tokio::test]
    async fn 收到BYE立即摘链并触发LinkLost() {
        let (hub, mut rx) = bare_hub();
        let mut bob = start_bob().await;
        let (alice, mut bob_session) = connect_pair(&mut bob).await;
        hub.attach(alice).await;
        assert!(hub.is_online("bob").await);

        bob_session
            .send(&P2pMsg::Bye(Bye {
                reason: "test_close".to_owned(),
            }))
            .await
            .expect("发 BYE 失败");

        timeout(Duration::from_secs(2), async {
            while hub.is_online("bob").await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("收到 BYE 后应立即从连接池摘除");

        let mut saw_link_lost = false;
        while let Ok(Some(event)) = timeout(Duration::from_millis(200), rx.recv()).await {
            if matches!(event, MsgEvent::LinkLost { .. }) {
                saw_link_lost = true;
            }
        }
        assert!(saw_link_lost, "BYE 摘链后应广播 LinkLost");
    }

    #[tokio::test]
    async fn 心跳_PING得到PONG时保持在线且不广播LinkLost() {
        let (hub, mut rx) =
            hub_with_heartbeat(Duration::from_millis(60), Duration::from_millis(60), 2);
        let mut bob = start_bob().await;
        let (alice, mut bob_session) = connect_pair(&mut bob).await;
        hub.attach(alice).await;

        // 对端像真实客户端一样回 PONG，并统计被探测了几次。
        let pings = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let pings_seen = Arc::clone(&pings);
        let responder = tokio::spawn(async move {
            loop {
                match timeout(Duration::from_secs(2), bob_session.recv()).await {
                    Ok(Ok(Some(P2pMsg::Ping(_)))) => {
                        pings_seen.fetch_add(1, Ordering::SeqCst);
                        if bob_session.send(&P2pMsg::Pong(Empty {})).await.is_err() {
                            break;
                        }
                    }
                    // 心跳之外不该有别的帧；真收到也不影响本用例（保持应答循环）。
                    Ok(Ok(Some(_))) => {}
                    _ => break,
                }
            }
        });

        tokio::time::sleep(Duration::from_millis(450)).await;
        assert!(hub.is_online("bob").await, "对端正常回 PONG 时不应摘链");
        assert!(
            pings.load(Ordering::SeqCst) >= 2,
            "空闲超过阈值后应反复发出 PING 并被应答，实际 {} 次",
            pings.load(Ordering::SeqCst)
        );

        // 在停掉对端应答之前检查事件流：正常应答期间不该出现 LinkLost。
        // （abort 之后对端 socket 关闭，摘链广播 LinkLost 是预期行为，不能算进断言。）
        let mut saw_link_lost = false;
        while let Ok(Some(event)) = timeout(Duration::from_millis(150), rx.recv()).await {
            if matches!(event, MsgEvent::LinkLost { .. }) {
                saw_link_lost = true;
            }
        }
        assert!(!saw_link_lost, "正常应答的链路不应广播 LinkLost");
        responder.abort();
    }

    #[tokio::test]
    async fn 心跳_连续两次无应答摘链并让在途文本退回queued() {
        let (hub, mut rx) =
            hub_with_heartbeat(Duration::from_millis(50), Duration::from_millis(50), 2);
        let mut bob = start_bob().await;
        // 对端连接**一直不关**：模拟半开——TCP 没断、读端不再有任何回应。
        let (alice, _bob_session) = connect_pair(&mut bob).await;
        hub.attach(alice).await;

        // 在途文本：判死时必须被立即唤醒并退回队列（不能傻等 10s ACK 超时）。
        let send_hub = hub.clone();
        let task = tokio::spawn(async move {
            send_hub
                .send_text("bob", "半开链路里的消息", Some("m-hb".to_owned()), false)
                .await
        });
        wait_pending(&hub, "m-hb").await;

        let started = Instant::now();
        timeout(Duration::from_secs(2), async {
            while hub.is_online("bob").await {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("连续两次无应答后应摘链");

        // 不是第一发 PING 就判死：至少要走完「首次探测 + 一次重试」两段应答宽限。
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "判死过早：实际仅 {:?}",
            started.elapsed()
        );

        let outcome = timeout(Duration::from_secs(2), task)
            .await
            .expect("心跳判死后在途发送应被立即唤醒")
            .expect("发送任务不应 panic")
            .expect("send_text 返回错误");
        assert!(
            matches!(outcome, SendOutcome::Queued { ref msg_id } if msg_id == "m-hb"),
            "心跳判死后普通文本应退回队列，实际 {outcome:?}"
        );

        let mut saw_link_lost = false;
        let mut saw_queued = false;
        while let Ok(Some(event)) = timeout(Duration::from_millis(200), rx.recv()).await {
            match event {
                MsgEvent::LinkLost { .. } => saw_link_lost = true,
                MsgEvent::Status {
                    status: MessageStatus::Queued,
                    ..
                } => saw_queued = true,
                _ => {}
            }
        }
        assert!(saw_link_lost, "心跳判死应广播 LinkLost 以触发重连补发");
        assert!(saw_queued, "被中断的普通文本应广播 queued 状态");
    }

    #[tokio::test]
    async fn 收到PING立即回PONG且不产生界面事件() {
        // 心跳周期取默认大值：本用例只验证「收到就回」这条即时路径。
        let (hub, mut rx) = hub_with_heartbeat(
            P2P_HEARTBEAT_AFTER,
            P2P_HEARTBEAT_RESPONSE_TIMEOUT,
            P2P_HEARTBEAT_MAX_MISSES,
        );
        let mut bob = start_bob().await;
        let (alice, mut bob_session) = connect_pair(&mut bob).await;
        hub.attach(alice).await;

        bob_session
            .send(&P2pMsg::Ping(Empty {}))
            .await
            .expect("发 PING 失败");

        let reply = timeout(Duration::from_secs(2), bob_session.recv())
            .await
            .expect("等 PONG 超时")
            .expect("读 PONG 失败");
        assert!(
            matches!(reply, Some(P2pMsg::Pong(_))),
            "收到 PING 必须立即回 PONG，实际 {reply:?}"
        );

        // 对端发来的 PONG 同样只重置计时：不报错、不进 UI、链路保持。
        bob_session
            .send(&P2pMsg::Pong(Empty {}))
            .await
            .expect("发 PONG 失败");
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(hub.is_online("bob").await, "心跳帧不应影响链路状态");
        assert!(
            rx.try_recv().is_err(),
            "心跳帧不应产生任何界面事件或落库事件"
        );
    }

    #[tokio::test]
    async fn 持续入站帧时不发PING也不误判断链() {
        let (hub, mut rx) =
            hub_with_heartbeat(Duration::from_millis(80), Duration::from_millis(40), 2);
        let mut bob = start_bob().await;
        let (alice, mut bob_session) = connect_pair(&mut bob).await;
        hub.attach(alice).await;

        // 每 30ms 来一条 TYPING（远小于 80ms 空闲阈值），持续约 360ms：
        // 入站帧不断，就不该触发 PING，更不该判死。
        for i in 0..12 {
            bob_session
                .send(&P2pMsg::Typing(Typing {
                    is_typing: i % 2 == 0,
                }))
                .await
                .expect("发 TYPING 失败");

            // 每轮瞄一眼对端是否发来了帧：活跃期间不应被心跳探测打扰。
            match timeout(Duration::from_millis(10), bob_session.recv()).await {
                Err(_) => {}
                Ok(Ok(Some(P2pMsg::Ping(_)))) => {
                    panic!("持续有入站帧时不应发 PING")
                }
                Ok(other) => panic!("活跃链路不该收到其他帧：{other:?}"),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        assert!(hub.is_online("bob").await, "持续有入站帧时不应判死");

        let mut typing_events = 0;
        while let Ok(event) = rx.try_recv() {
            match event {
                MsgEvent::Typing { .. } => typing_events += 1,
                MsgEvent::LinkLost { .. } => panic!("活跃链路不应广播 LinkLost"),
                _ => {}
            }
        }
        assert_eq!(typing_events, 12, "TYPING 事件应照常上抛，不受心跳影响");
    }
}
