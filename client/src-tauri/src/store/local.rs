//! 消息与会话摘要的读写（data-model §3.1 / §3.2 / §4）。
//!
//! 只做"落库这一层"，不做业务判断：什么时候落、落哪个状态由调用方决定
//! （发送前落 `sending`、离线落 `queued`、收 ACK 改 `delivered`）。
//!
//! 两个容易写错的地方，在这里定死：
//!
//! - **唯一索引冲突不是错误**。同一条消息重传时插入会撞 `E11000`，那是"已经存过了"，
//!   按重复帧处理即可。抛出去会变成用户可见的报错，而触发条件只是网络抖了一下。
//! - **分页用 `ts` 游标而不是 skip**。并发写入时 offset 会漏条或重复，
//!   而"往上翻历史发现少了一条"是最难被发现的 bug。

use mongodb::bson::{doc, Document};
use serde::Serialize;

use super::{is_duplicate_key, LocalStore, StoreError};

/// 消息状态（data-model §3.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageStatus {
    /// 对方离线，压在本地队列里等补发。
    Queued,
    /// 已落库、正在等 `ACK`。
    Sending,
    /// 已送达（收到对端 `ACK`）。
    Delivered,
    /// 超时未收到 `ACK`。
    Failed,
    /// 已读（M4 的已读回执用）。
    Read,
}

impl MessageStatus {
    /// 落库用的字符串值。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Sending => "sending",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::Read => "read",
        }
    }
}

/// 一条本地消息。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredMessage {
    /// 幂等键（UUID v4）。
    pub msg_id: String,
    /// 会话标识：对方 userId。
    pub conv_id: String,
    /// `out` / `in`。
    pub direction: String,
    /// 文本内容。
    pub content: String,
    /// 毫秒时间戳。
    pub ts: i64,
    /// 状态字符串（与 [`MessageStatus::as_str`] 同源）。
    pub status: String,
}

/// 会话摘要（列表页用，避免扫 `messages`）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSummary {
    /// 对方 userId。
    pub peer_id: String,
    /// 最后一条消息时间（毫秒）；从未有过为 0。
    pub last_msg_at: i64,
    /// 最后一条消息摘要。
    pub last_preview: String,
    /// 未读数。
    pub unread: i64,
}

impl LocalStore {
    /// 插入一条消息。返回 `false` 表示已存在（唯一索引拦下）。
    pub async fn insert_message(
        &self,
        owner_id: &str,
        msg: &StoredMessage,
    ) -> Result<bool, StoreError> {
        let document = doc! {
            "ownerId": owner_id,
            "convId": &msg.conv_id,
            "msgId": &msg.msg_id,
            "direction": &msg.direction,
            "type": "text",
            "content": &msg.content,
            "ts": mongodb::bson::DateTime::from_millis(msg.ts),
            "status": &msg.status,
            "burn": false,
            "deleted": false,
        };

        match self.messages().insert_one(document).await {
            Ok(_) => Ok(true),
            // 已经存过：这是重传，不是错误。
            Err(err) if is_duplicate_key(&err) => Ok(false),
            Err(err) => Err(StoreError::Mongo(err)),
        }
    }

    /// 改消息状态。只按 `(ownerId, msgId)` 定位，不碰其它字段。
    pub async fn mark_status(
        &self,
        owner_id: &str,
        msg_id: &str,
        status: MessageStatus,
    ) -> Result<(), StoreError> {
        self.messages()
            .update_one(
                doc! { "ownerId": owner_id, "msgId": msg_id },
                doc! { "$set": { "status": status.as_str() } },
            )
            .await?;

        Ok(())
    }

    /// 拉历史：按时间**倒序**取 `limit` 条，再翻成升序返回。
    ///
    /// `before_ts` 是向上加载更早消息的游标（严格小于）。不提供它时取最新一页。
    pub async fn history(
        &self,
        owner_id: &str,
        conv_id: &str,
        before_ts: Option<i64>,
        limit: i64,
    ) -> Result<Vec<StoredMessage>, StoreError> {
        let mut filter = doc! {
            "ownerId": owner_id,
            "convId": conv_id,
            "deleted": false,
        };

        if let Some(before) = before_ts {
            filter.insert(
                "ts",
                doc! { "$lt": mongodb::bson::DateTime::from_millis(before) },
            );
        }

        let mut cursor = self
            .messages()
            .find(filter)
            .sort(doc! { "ts": -1 })
            .limit(limit)
            .await?;

        let mut items = Vec::new();
        while cursor.advance().await? {
            items.push(document_to_message(&cursor.deserialize_current()?));
        }

        // 倒序取出、升序返回：界面按时间从上往下画，而分页游标必须是"更早的"。
        items.reverse();
        Ok(items)
    }

    /// 更新会话摘要。`unread_delta` 为 1 表示"收到一条未读"，0 表示只是自己发了一条。
    ///
    /// 用 `$max` 更新 `lastMsgAt`：补发历史消息时 `ts` 可能比现有摘要更早，
    /// 不能把列表顶回旧位置。`$setOnInsert` 保证首次插入时有完整字段。
    pub async fn touch_conversation(
        &self,
        owner_id: &str,
        peer_id: &str,
        ts: i64,
        preview: &str,
        unread_delta: i64,
    ) -> Result<(), StoreError> {
        let mut update = doc! {
            "$max": { "lastMsgAt": mongodb::bson::DateTime::from_millis(ts) },
            "$set": { "lastPreview": preview },
        };

        if unread_delta != 0 {
            update.insert("$inc", doc! { "unread": unread_delta });
        } else {
            update.insert("$setOnInsert", doc! { "unread": 0_i64 });
        }

        self.conversations()
            .update_one(doc! { "ownerId": owner_id, "peerId": peer_id }, update)
            .upsert(true)
            .await?;

        Ok(())
    }

    /// 进入会话时清零未读。
    pub async fn clear_unread(&self, owner_id: &str, peer_id: &str) -> Result<(), StoreError> {
        self.conversations()
            .update_one(
                doc! { "ownerId": owner_id, "peerId": peer_id },
                doc! { "$set": { "unread": 0_i64 } },
            )
            .await?;

        Ok(())
    }

    /// 会话列表，按最后消息时间倒序。
    pub async fn list_conversations(
        &self,
        owner_id: &str,
    ) -> Result<Vec<ConversationSummary>, StoreError> {
        let mut cursor = self
            .conversations()
            .find(doc! { "ownerId": owner_id })
            .sort(doc! { "lastMsgAt": -1 })
            .await?;

        let mut items = Vec::new();
        while cursor.advance().await? {
            items.push(document_to_conversation(&cursor.deserialize_current()?));
        }

        Ok(items)
    }

    /// 待发队列，按时间**升序**（补发必须保序）。
    pub async fn queued(
        &self,
        owner_id: &str,
        limit: i64,
    ) -> Result<Vec<StoredMessage>, StoreError> {
        let mut cursor = self
            .messages()
            .find(doc! { "ownerId": owner_id, "status": "queued" })
            .sort(doc! { "ts": 1 })
            .limit(limit)
            .await?;

        let mut items = Vec::new();
        while cursor.advance().await? {
            items.push(document_to_message(&cursor.deserialize_current()?));
        }

        Ok(items)
    }

    /// 某个会话的待发队列，按时间升序。
    ///
    /// 补发必须按会话取，不能"取全部再过滤"：别的会话压得多时，
    /// 这个会话的消息永远排不进前 N 条，表现为"对方上线了但消息不来"。
    pub async fn queued_for(
        &self,
        owner_id: &str,
        conv_id: &str,
        limit: i64,
    ) -> Result<Vec<StoredMessage>, StoreError> {
        let mut cursor = self
            .messages()
            .find(doc! {
                "ownerId": owner_id,
                "convId": conv_id,
                "status": "queued",
            })
            .sort(doc! { "ts": 1 })
            .limit(limit)
            .await?;

        let mut items = Vec::new();
        while cursor.advance().await? {
            items.push(document_to_message(&cursor.deserialize_current()?));
        }

        Ok(items)
    }

    /// 把卡在 `sending` 的消息退回 `queued`。
    ///
    /// 补发时先标 `sending` 再发帧，如果进程恰好这时被杀，这条消息既不在队列里、
    /// 也没送出——不修的话它会永远停在 `sending`：界面显示"发送中"，永远不会变。
    /// 每次建立连接时跑一次（有索引、量很小）。
    pub async fn requeue_stuck(&self, owner_id: &str) -> Result<u64, StoreError> {
        let result = self
            .messages()
            .update_many(
                doc! { "ownerId": owner_id, "status": "sending" },
                doc! { "$set": { "status": "queued" } },
            )
            .await?;

        Ok(result.modified_count)
    }

    /// 当前待发条数。入队前检查上限用（不是入队后回滚）。
    pub async fn queued_count(&self, owner_id: &str) -> Result<u64, StoreError> {
        let count = self
            .messages()
            .count_documents(doc! { "ownerId": owner_id, "status": "queued" })
            .await?;

        Ok(count)
    }
}

/// `Document` → [`StoredMessage`]。缺字段用空值兜底：历史库里可能有旧格式，
/// 让列表因为一条畸形文档整体打不开是最糟的降级。
fn document_to_message(document: &Document) -> StoredMessage {
    StoredMessage {
        msg_id: document.get_str("msgId").unwrap_or_default().to_owned(),
        conv_id: document.get_str("convId").unwrap_or_default().to_owned(),
        direction: document.get_str("direction").unwrap_or_default().to_owned(),
        content: document.get_str("content").unwrap_or_default().to_owned(),
        ts: document
            .get_datetime("ts")
            .map(|value| value.timestamp_millis())
            .unwrap_or(0),
        status: document.get_str("status").unwrap_or_default().to_owned(),
    }
}

fn document_to_conversation(document: &Document) -> ConversationSummary {
    ConversationSummary {
        peer_id: document.get_str("peerId").unwrap_or_default().to_owned(),
        last_msg_at: document
            .get_datetime("lastMsgAt")
            .map(|value| value.timestamp_millis())
            .unwrap_or(0),
        last_preview: document
            .get_str("lastPreview")
            .unwrap_or_default()
            .to_owned(),
        unread: document.get_i64("unread").unwrap_or(0),
    }
}
