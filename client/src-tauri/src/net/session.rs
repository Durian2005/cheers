//! P2P 连接之上的会话层：发文本、等 `ACK`、离线补发（T3.5–T3.7）。
//!
//! 为什么单独一层而不塞进 `p2p`：`p2p` 只管"这条连接可不可信、能不能读写一帧"，
//! 一旦掺进落库、ACK 超时、队列补发，那些逻辑就无法在不建连接的情况下测试了。
//!
//! 三条顺序在本层定死（data-model §4）：
//!
//! 1. **先落库再发帧**。反过来（先发后落）会在崩溃时丢消息，而且没法重发——
//!    "发出去了但库里没有"是最难补的状态。
//! 2. **等 `ACK` 才算送达**。10 秒没等到就标 `failed`，不假装成功。
//! 3. **补发必须保序且串行**。前一条没 `ACK` 不放下一条；并发补发会让对方看到乱序，
//!    而乱序在聊天里是"语义错误"，不只是显示问题。
//!
//! 连接读写分离（[`crate::net::p2p::P2pSession::split`]）是这些并发的前提：
//! 读端长期阻塞在"等下一帧"，共用一把锁会让发送永远拿不到锁。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, Mutex, RwLock};
use tokio::time::timeout;

use peerline_protocol::msg::{Ack, P2pMsg, Text};

use super::p2p::{P2pSession, P2pWriter, SelfProfile};
use crate::store::local::{MessageStatus, StoredMessage};
use crate::store::LocalStore;

/// 单条文本上限（FR-M2）。超长在客户端就拒，不产生网络请求。
pub const MAX_TEXT_CHARS: usize = 4000;

/// 离线队列上限（FR-M13）。到顶时拒绝入队并明确告知，不静默丢弃。
pub const MAX_QUEUED: u64 = 500;

/// 等 `ACK` 的超时。
pub const ACK_TIMEOUT: Duration = Duration::from_secs(10);

/// 队列里一次取多少条补发。取太多会让"中途断线"时已标记的状态过于乐观。
const FLUSH_BATCH: i64 = 50;

/// 会话层对外事件。`events.rs` 负责翻成 `域:动作` 的 Tauri 事件。
#[derive(Debug, Clone)]
pub enum MsgEvent {
    /// 收到一条新消息（已去重、已落库）。
    New {
        /// 对方 userId。
        peer_id: String,
        /// 消息本体。
        message: StoredMessage,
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
}

/// 发送结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendOutcome {
    /// 已送达（收到 `ACK`）。
    Delivered {
        /// 消息 id。
        msg_id: String,
    },
    /// 对方不在线，已压入本地队列。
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
}

/// 一条已建立的连接：只留下写端，读端被独立的读任务持有。
#[derive(Clone)]
struct LinkHandle {
    writer: Arc<Mutex<P2pWriter>>,
}

/// P2P 会话中心。所有 Tauri 命令共享一份（放在 `AppState` 里）。
#[derive(Clone)]
pub struct P2pHub {
    owner: Arc<RwLock<Option<SelfProfile>>>,
    store: Arc<RwLock<Option<LocalStore>>>,
    links: Arc<Mutex<HashMap<String, LinkHandle>>>,
    /// 等待 `ACK` 的消息：`msgId` → 回执通道。
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
    /// 正在补发的会话，用于防抖（一次上线可能触发多个事件）。
    flushing: Arc<Mutex<HashSet<String>>>,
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

    /// 接管一条已认证的 P2P 连接：拆成读写两半，起读任务，并触发一次补发。
    pub async fn attach(&self, session: P2pSession) {
        // 先把上次崩溃遗留的 `sending` 退回队列，否则它们永远不会被补发。
        // 放在 attach 里而不是登录时：这里 owner 已确定，且"有连接了才需要补发"。
        if let (Some(owner), Some(store)) = (self.owner_id().await, self.store().await) {
            match store.requeue_stuck(&owner).await {
                Ok(0) => {}
                Ok(count) => eprintln!("[peerline] 恢复 {count} 条上次未送达的消息"),
                Err(err) => eprintln!("[peerline] 恢复待发消息失败：{err}"),
            }
        }

        let peer_id = session.user_id().to_owned();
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
                },
            );
        }

        // 读任务：负责收文本、回 ACK、唤醒等 ACK 的发送方。
        let hub = self.clone();
        let read_peer = peer_id.clone();
        tokio::spawn(async move {
            loop {
                match reader.recv().await {
                    Ok(Some(msg)) => hub.handle_inbound(&read_peer, msg, &writer).await,
                    // 未知 type：向前兼容，继续读。
                    Ok(None) => continue,
                    // 对端关闭或链路出错：这条连接作废。
                    Err(err) => {
                        eprintln!("[peerline] P2P 读循环结束（{read_peer}）：{err}");
                        break;
                    }
                }
            }

            // 只清理"自己这条"：新连接可能已经顶替进来。
            let mut links = hub.links.lock().await;
            if let Some(current) = links.get(&read_peer) {
                if Arc::ptr_eq(&current.writer, &writer) {
                    links.remove(&read_peer);
                }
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
                    eprintln!("[peerline] 丢弃超长消息（来自 {peer_id}）");
                    return;
                }

                // ACK 的含义是「我已经可靠地收下了」，所以只有**真的落库之后**才能回。
                // 落库不成就直接 return：对面 10 秒后标 failed，用户知道没送到。
                // 反过来（先 ACK 再落库、或落库失败也 ACK）会让消息静默消失，
                // 而发送方看到的是「已送达」——这是最坏的一种失败。
                let Some(owner) = self.owner_id().await else {
                    eprintln!("[peerline] 未登录时收到消息，拒绝 ACK（{peer_id}）");
                    return;
                };

                let Some(store) = self.store().await else {
                    eprintln!("[peerline] 本地库不可用，拒绝 ACK（{peer_id}）");
                    return;
                };

                let stored = StoredMessage {
                    msg_id: text.msg_id.clone(),
                    conv_id: peer_id.to_owned(),
                    direction: "in".to_owned(),
                    content: text.content.clone(),
                    ts: text.ts,
                    status: MessageStatus::Delivered.as_str().to_owned(),
                };

                match store.insert_message(&owner, &stored).await {
                    // false = 重复帧（网络抖动重传）：不重复上屏、不重复计数，但要回 ACK。
                    Ok(false) => {
                        eprintln!(
                            "[peerline] 重复消息帧（{peer_id} / {}），不重复上屏",
                            text.msg_id
                        );
                    }
                    Ok(true) => {
                        let preview = preview_of(&text.content);
                        let _ = store
                            .touch_conversation(&owner, peer_id, text.ts, &preview, 1)
                            .await;

                        let _ = self.events.send(MsgEvent::New {
                            peer_id: peer_id.to_owned(),
                            message: stored,
                        });
                    }
                    Err(err) => {
                        eprintln!("[peerline] 消息落库失败，拒绝 ACK（{peer_id}）：{err}");
                        return;
                    }
                }

                let ack = P2pMsg::Ack(Ack {
                    msg_id: text.msg_id,
                    ts: now_millis(),
                });

                if writer.lock().await.send(&ack).await.is_err() {
                    eprintln!("[peerline] 回 ACK 失败（{peer_id}）");
                }
            }

            P2pMsg::Ack(ack) => {
                if let Some(reply) = self.pending.lock().await.remove(&ack.msg_id) {
                    // 发送方可能已经超时放弃，send 失败是正常情况。
                    let _ = reply.send(());
                }
            }

            P2pMsg::Bye(bye) => {
                eprintln!("[peerline] 对端断开（{peer_id}）：{}", bye.reason);
            }

            // 其余类型（TYPING / READ / FILE_*）留给后续里程碑。
            _ => {}
        }
    }

    /// 发送一条文本。
    ///
    /// 在线：落库 `sending` → 发帧 → 等 `ACK`（10 秒）→ `delivered` / `failed`。
    /// 离线：落库 `queued`，等对方上线由 [`Self::flush_queue`] 补发。
    pub async fn send_text(
        &self,
        peer_id: &str,
        content: &str,
        msg_id: Option<String>,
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
        let link = self.links.lock().await.get(peer_id).cloned();

        let Some(link) = link else {
            // 离线：入队。上限在入队**前**检查，不是入队后回滚。
            return self.enqueue(&owner, peer_id, &content, ts, msg_id).await;
        };

        // 在线：先落库（`sending`）再发帧。落库失败就不发——
        // 否则会出现"对方收到了、我这边没有记录"的状态，重启后无法对账。
        let stored = StoredMessage {
            msg_id: msg_id.clone(),
            conv_id: peer_id.to_owned(),
            direction: "out".to_owned(),
            content: content.clone(),
            ts,
            status: MessageStatus::Sending.as_str().to_owned(),
        };

        if let Some(store) = self.store().await {
            store
                .insert_message(&owner, &stored)
                .await
                .map_err(|err| SendError::Storage(err.to_string()))?;
            let preview = preview_of(&content);
            let _ = store
                .touch_conversation(&owner, peer_id, ts, &preview, 0)
                .await;
        }

        self.emit_status(peer_id, &msg_id, MessageStatus::Sending);

        let (reply_tx, reply_rx) = oneshot::channel();
        self.pending.lock().await.insert(msg_id.clone(), reply_tx);

        let frame = P2pMsg::Text(Text {
            msg_id: msg_id.clone(),
            ts,
            content: content.clone(),
            burn: None,
            reveal_sec: None,
        });

        if link.writer.lock().await.send(&frame).await.is_err() {
            self.pending.lock().await.remove(&msg_id);
            self.settle(&owner, peer_id, &msg_id, MessageStatus::Failed)
                .await;
            return Ok(SendOutcome::Failed {
                msg_id,
                reason: "connection_lost",
            });
        }

        match timeout(ACK_TIMEOUT, reply_rx).await {
            Ok(Ok(())) => {
                self.settle(&owner, peer_id, &msg_id, MessageStatus::Delivered)
                    .await;
                Ok(SendOutcome::Delivered { msg_id })
            }
            // 超时或回执通道被丢弃：都不算送达。
            _ => {
                self.pending.lock().await.remove(&msg_id);
                self.settle(&owner, peer_id, &msg_id, MessageStatus::Failed)
                    .await;
                Ok(SendOutcome::Failed {
                    msg_id,
                    reason: "ack_timeout",
                })
            }
        }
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
            eprintln!("[peerline] 补发中断（{peer_id}）：{err}");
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

                // 先改 sending 再发：补发的中途崩溃时，这条不会既不在队列又没发出去。
                // 它停在 `sending`，重启后既不会被补发也不会被误认为已送达。
                let _ = store
                    .mark_status(&owner, &msg.msg_id, MessageStatus::Sending)
                    .await;
                self.emit_status(peer_id, &msg.msg_id, MessageStatus::Sending);

                let (reply_tx, reply_rx) = oneshot::channel();
                self.pending
                    .lock()
                    .await
                    .insert(msg.msg_id.clone(), reply_tx);

                if link.writer.lock().await.send(&frame).await.is_err() {
                    self.pending.lock().await.remove(&msg.msg_id);
                    // 发不出去：退回 queued，等下次上线。
                    let _ = store
                        .mark_status(&owner, &msg.msg_id, MessageStatus::Queued)
                        .await;
                    self.emit_status(peer_id, &msg.msg_id, MessageStatus::Queued);
                    return Ok(());
                }

                match timeout(ACK_TIMEOUT, reply_rx).await {
                    Ok(Ok(())) => {
                        self.settle(&owner, peer_id, &msg.msg_id, MessageStatus::Delivered)
                            .await;
                    }
                    _ => {
                        self.pending.lock().await.remove(&msg.msg_id);
                        // 没等到 ACK：保持 queued，下次上线再试。
                        let _ = store
                            .mark_status(&owner, &msg.msg_id, MessageStatus::Queued)
                            .await;
                        self.emit_status(peer_id, &msg.msg_id, MessageStatus::Queued);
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
                eprintln!("[peerline] 状态落库失败（{msg_id}）：{err}");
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
}

/// 会话列表里的最后一条摘要（data-model §3.2 的 `lastPreview`）。
///
/// 截 40 字符并压平换行：列表每行只放得下一行字，把整段消息塞进摘要字段
/// 会让列表页每次加载都要传几 KB 无用文本。
fn preview_of(content: &str) -> String {
    let flat: String = content.chars().take(40).collect();
    flat.replace('\n', " ")
}

/// 当前毫秒时间戳。
fn now_millis() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp_nanos() as i64 / 1_000_000
}
