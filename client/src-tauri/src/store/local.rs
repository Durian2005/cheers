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

use mongodb::bson::{doc, Bson, Document};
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
    /// 已读（对方打开会话后回 `READ`，从 `delivered` 升级而来）。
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
    /// 文本内容。文件消息为空串；**闪照文字也为空**（密文在 `enc`，T4.7）。
    pub content: String,
    /// 毫秒时间戳。
    pub ts: i64,
    /// 状态字符串（与 [`MessageStatus::as_str`] 同源）。
    pub status: String,
    /// `text` / `file` / `image`。旧消息缺省按 `text` 处理。
    pub msg_type: String,
    /// 文件元数据；文本消息为 `None`。见 [`FileMeta`]。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_meta: Option<FileMeta>,

    /// 闪照元数据；普通消息为 `None`（`Some` 即 `burn=true`）。
    ///
    /// 打包成一个可选对象而不是三个平铺字段：`burn` / `burnedAt` / `revealSec` / `enc`
    /// 只在闪照上同时有意义，平铺会让每个构造点都要写四行 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub burn_meta: Option<BurnMeta>,
}

/// 一条闪照的本地状态（data-model §3.1 的 `burn` / `burnedAt` / `revealSec` / `enc`）。
///
/// `burned_at` 非空即"已焚毁"：此时 `content` 与 `enc` 都已清空，只剩占位。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BurnMeta {
    /// 焚毁时间（毫秒）；`None` = 还没看过。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub burned_at: Option<i64>,

    /// 揭开时长（秒）。仅文字闪照有值，且**由发送方算好**，接收方只读不重算。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reveal_sec: Option<u8>,

    /// 解密材料。焚毁后为 `None`——那时再留着 key 就只是让人误以为还能解。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enc: Option<EncBlob>,
}

/// 闪照加密材料（data-model §3.1 `enc`）。
///
/// 与 ADR-010 的口径一致：**key 和密文在同一台机器上**，这不是防本机权限的加密，
/// 目的是"库里搜不到明文"。注释里不要写成"加密所以安全"。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EncBlob {
    /// 算法标识，目前恒为 `A256GCM`。
    pub alg: String,

    /// 文字闪照的密文（Base64，含 GCM tag）。图片闪照为空——它的密文在磁盘文件里。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cipher: Option<String>,

    /// AES-256 密钥（Base64，32 字节）。
    pub key: String,

    /// nonce 随机前缀（Base64，8 字节）。
    pub iv: String,

    /// 明文字符数（文字闪照）/ 0（图片）。**只用于遮罩铺块**：
    /// 遮罩要按字符数铺 `█`，而 `content` 必须为空，没有别的地方能拿到这个数。
    pub len: i64,
}

/// 文件消息的传输元数据（data-model §3.1 `fileMeta`）。
///
/// `status` 回答"这条消息有没有送到对方"，这里回答"这份文件传到哪一步了"——
/// 两个问题混在一个字段里，会让所有既有 `status` 判断都要重新理解文件语义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileMeta {
    /// **净化后**的文件名（去路径、去控制字符、≤ 120 字符）。
    pub name: String,
    /// 字节数，≤ [`crate::net::file::MAX_FILE_SIZE`]。
    pub size: u64,
    /// 原始文件哈希（小写 hex）；闪照图片按明文计算（本卡不涉及）。
    pub sha256: String,
    /// 固定 64 KiB。
    pub chunk_size: u32,
    /// `FILE_CHUNK` 的归属键，进程内唯一（协议里是 u32）。
    pub file_id: u32,
    /// 传输阶段（`offered` / `transferring` / `done` / `failed` / `canceled` / `rejected`…）。
    pub state: String,
    /// `state=failed/canceled` 时的原因码，对齐协议 §4.3 的 `reason` 枚举。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 已传字节数，用于重启后的进度显示（不追求精确到块）。
    pub transferred: u64,
    /// 本地路径：发送方是源文件，接收方完成后是落盘位置。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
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

/// 按 fileId 反查文件消息的结果（迟到的 `FILE_ERROR` 收尾用）。
#[derive(Debug, Clone)]
pub struct FoundFileMsg {
    /// 消息幂等键，喂给 [`Self::update_file_state`]。
    pub msg_id: String,
    /// `fileMeta.state` 的当前值（调用方自行判断是否需要改）。
    pub state: String,
}

impl LocalStore {
    /// 插入一条消息。返回 `false` 表示已存在（唯一索引拦下）。
    pub async fn insert_message(
        &self,
        owner_id: &str,
        msg: &StoredMessage,
    ) -> Result<bool, StoreError> {
        let mut document = doc! {
            "ownerId": owner_id,
            "convId": &msg.conv_id,
            "msgId": &msg.msg_id,
            "direction": &msg.direction,
            "type": &msg.msg_type,
            "content": &msg.content,
            "ts": mongodb::bson::DateTime::from_millis(msg.ts),
            "status": &msg.status,
            "burn": msg.burn_meta.is_some(),
            "deleted": false,
        };

        if let Some(meta) = &msg.file_meta {
            document.insert("fileMeta", file_meta_to_bson(meta));
        }

        if let Some(burn) = &msg.burn_meta {
            if let Some(burned_at) = burn.burned_at {
                document.insert("burnedAt", mongodb::bson::DateTime::from_millis(burned_at));
            }
            if let Some(reveal_sec) = burn.reveal_sec {
                document.insert("revealSec", i32::from(reveal_sec));
            }
            if let Some(enc) = &burn.enc {
                document.insert("enc", enc_to_bson(enc));
            }
        }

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

    /// 已读回执（protocol §4.5）：把 `msg_id` 及更早（`ts <=` 它）的本端外发
    /// `delivered` 消息升级为 `read`，返回实际被改动的 msgId 列表。
    ///
    /// 只动本端发出的消息：`READ` 是对方发来的回执，不该改写对方发来的那半段历史。
    /// 只升不降：`failed` / `queued` / `sending` / `burned` 保持原状——没送达的消息
    /// 不能因为"后面那条已读"就假装对方看过；闪照已经焚毁，升级成已读没有意义。
    pub async fn mark_read_up_to(
        &self,
        owner_id: &str,
        peer_id: &str,
        msg_id: &str,
    ) -> Result<Vec<String>, StoreError> {
        let target = self
            .messages()
            .find_one(doc! {
                "ownerId": owner_id,
                "convId": peer_id,
                "msgId": msg_id,
                "direction": "out",
                "deleted": false,
            })
            .await?;
        let Some(target) = target else {
            // 不认识的 msgId（旧帧重放 / 对端记错了）：静默忽略，不回错误帧。
            return Ok(Vec::new());
        };
        let Some(ts) = target
            .get_datetime("ts")
            .map(|value| value.timestamp_millis())
            .ok()
        else {
            return Ok(Vec::new());
        };

        let filter = doc! {
            "ownerId": owner_id,
            "convId": peer_id,
            "direction": "out",
            "status": MessageStatus::Delivered.as_str(),
            "burn": { "$ne": true },
            "deleted": false,
            "ts": { "$lte": mongodb::bson::DateTime::from_millis(ts) },
        };

        let mut changed = Vec::new();
        let mut cursor = self
            .messages()
            .find(filter.clone())
            .projection(doc! { "msgId": 1 })
            .await?;
        while cursor.advance().await? {
            let document = cursor.deserialize_current()?;
            if let Ok(id) = document.get_str("msgId") {
                changed.push(id.to_owned());
            }
        }
        if changed.is_empty() {
            return Ok(changed);
        }

        self.messages()
            .update_many(
                filter,
                doc! { "$set": { "status": MessageStatus::Read.as_str() } },
            )
            .await?;

        Ok(changed)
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
    /// 分两步写，是因为**预览必须跟着"最新那条"走，而 `lastMsgAt` 只许前进**：
    /// 补发/乱序到达的消息 `ts` 可能比摘要还早，一次 `$set` 会把列表预览改成很早
    /// 以前那条，时间却还是新的——界面上就是"时间最新、内容是旧的"，看着像记录乱序。
    ///
    /// 第一步把会话写出来并把 `lastMsgAt` 用 `$max` 推到新值；第二步只在
    /// `lastMsgAt <= ts`（也就是这条确实是最新的）时替换预览。多一次往返换来的是
    /// 摘要永远自洽，本地库上这点开销完全值得。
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

        // 第二步：只有"这条不早于摘要时间"才换预览。新建的摘要没有 `lastMsgAt` 之外
        // 的时间基准也没关系——第一步刚把它写成 `ts`，条件必然成立。
        self.conversations()
            .update_one(
                doc! {
                    "ownerId": owner_id,
                    "peerId": peer_id,
                    "lastMsgAt": { "$lte": mongodb::bson::DateTime::from_millis(ts) },
                },
                doc! { "$set": { "lastPreview": preview } },
            )
            .await?;

        Ok(())
    }

    /// 删除一条消息（本机副本）。
    ///
    /// 用**软删除**而不是 `delete_one`：P2P 有 ACK 补发，硬删之后同一条重传会重新插进来
    /// （唯一索引只挡"已存在"，挡不住"已删除"）。`deleted: true` 让 `history` 过滤掉它，
    /// 同时保留 `msgId` 继续拒重复帧；正文与附件元数据一并清空，库里不留内容。
    ///
    /// 返回该消息所属会话（`convId`），供前端刷新列表；消息本来就不存在时返回 `None`。
    pub async fn delete_message(
        &self,
        owner_id: &str,
        msg_id: &str,
    ) -> Result<Option<String>, StoreError> {
        // `find_one_and_update` 一次往返拿到"删除前"的文档：set 之后 convId 还在，
        // 但用返回值读更直接，也避免中间被别的写入改掉。
        let removed = self
            .messages()
            .find_one_and_update(
                doc! { "ownerId": owner_id, "msgId": msg_id, "deleted": false },
                delete_mark(),
            )
            .await?;

        let Some(document) = removed else {
            return Ok(None);
        };

        let conv_id = document.get_str("convId").unwrap_or_default().to_owned();
        self.rebuild_conversation(owner_id, &conv_id).await?;
        Ok(Some(conv_id))
    }

    /// 删除整个会话（本机副本）：消息软删、摘要删除。
    ///
    /// 返回被删掉的消息条数——界面用它给出"已删除 N 条"，也让"删了个空会话"看起来不像失败。
    pub async fn delete_conversation(
        &self,
        owner_id: &str,
        peer_id: &str,
    ) -> Result<u64, StoreError> {
        let result = self
            .messages()
            .update_many(
                doc! { "ownerId": owner_id, "convId": peer_id, "deleted": false },
                delete_mark(),
            )
            .await?;

        self.conversations()
            .delete_one(doc! { "ownerId": owner_id, "peerId": peer_id })
            .await?;

        Ok(result.modified_count)
    }

    /// 清空本机全部聊天记录：所有消息软删，会话摘要全删。
    ///
    /// 不动账号、好友、设置，也**不动磁盘上的文件**——"清空聊天"不该顺手删掉用户存的文件。
    pub async fn clear_all_messages(&self, owner_id: &str) -> Result<u64, StoreError> {
        let result = self
            .messages()
            .update_many(
                doc! { "ownerId": owner_id, "deleted": false },
                delete_mark(),
            )
            .await?;

        self.conversations()
            .delete_many(doc! { "ownerId": owner_id })
            .await?;

        Ok(result.modified_count)
    }

    /// 重算某会话的摘要。
    ///
    /// 删消息后必须做：摘要里的 `lastPreview` / `lastMsgAt` 还指着被删的那条时，
    /// 列表会继续显示已经删掉的内容——用户只会认为"没删干净"。
    /// 剩余为空就删掉摘要本身，会话随之从列表消失。
    async fn rebuild_conversation(&self, owner_id: &str, conv_id: &str) -> Result<(), StoreError> {
        let mut cursor = self
            .messages()
            .find(doc! { "ownerId": owner_id, "convId": conv_id, "deleted": false })
            .sort(doc! { "ts": -1 })
            .limit(1)
            .await?;

        if cursor.advance().await? {
            let document = cursor.deserialize_current()?;
            let ts = document
                .get_datetime("ts")
                .map(|value| value.timestamp_millis())
                .unwrap_or_default();

            self.conversations()
                .update_one(
                    doc! { "ownerId": owner_id, "peerId": conv_id },
                    doc! { "$set": {
                        "lastMsgAt": mongodb::bson::DateTime::from_millis(ts),
                        "lastPreview": preview_of_document(&document),
                    } },
                )
                .await?;
        } else {
            self.conversations()
                .delete_one(doc! { "ownerId": owner_id, "peerId": conv_id })
                .await?;
        }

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
    ///
    /// **排除 `peerId == ownerId` 的记录**：那不该存在，但换账号登录后会出现——
    /// 本地库按窗口档案（`im_client`）存、不按账号隔离，上一个账号的会话会留在库里；
    /// 用户点进去就以自己的身份写入一条"和自己在聊"的会话，界面上是一串 userId
    /// 加一句"离线 · 消息会排队"。宁可在这里挡掉，也不要把脏数据摆给用户看。
    pub async fn list_conversations(
        &self,
        owner_id: &str,
    ) -> Result<Vec<ConversationSummary>, StoreError> {
        let mut cursor = self
            .conversations()
            .find(doc! { "ownerId": owner_id, "peerId": { "$ne": owner_id } })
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

    /// 把卡在 `sending` 的普通外发文本退回 `queued`。
    ///
    /// 补发时先标 `sending` 再发帧，如果进程恰好这时被杀，这条消息既不在队列里、
    /// 也没送出——不修的话它会永远停在 `sending`：界面显示"发送中"，永远不会变。
    /// 每次建立连接时跑一次（有索引、量很小）。
    ///
    /// **必须排除闪照与文件**：闪照 `content` 为空（原文发出即焚）且 `burn=true`，
    /// 退回队列会把一条空消息当普通文本补发出去（违反 D9 / FR-B11）；文件走 `fileMeta`
    /// 自己的状态机（落盘 `type` 为 `file`/`image`），不能塞进文本队列。
    pub async fn requeue_stuck(&self, owner_id: &str) -> Result<u64, StoreError> {
        let result = self
            .messages()
            .update_many(
                doc! {
                    "ownerId": owner_id,
                    "direction": "out",
                    "type": "text",
                    "burn": false,
                    "status": "sending",
                },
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

    /// 更新文件传输状态。只动 `fileMeta` 的四个字段，不碰 `status`——
    /// 那是"消息是否送达"的语义，见 [`FileMeta`] 的说明。
    ///
    /// `transferred` 用 `$max` 而不是 `$set`：取消/失败与进度事件的写可能交错，
    /// 让一个过期的进度值把"已传 3 MB"覆盖回"已传 1 MB"毫无意义。
    pub async fn update_file_state(
        &self,
        owner_id: &str,
        msg_id: &str,
        state: &str,
        reason: Option<&str>,
        transferred: Option<u64>,
        local_path: Option<&str>,
    ) -> Result<(), StoreError> {
        let mut set = doc! { "fileMeta.state": state };
        if let Some(reason) = reason {
            set.insert("fileMeta.reason", reason);
        }
        if let Some(local_path) = local_path {
            set.insert("fileMeta.localPath", local_path);
        }

        let mut update = doc! { "$set": set };
        if let Some(transferred) = transferred {
            update.insert("$max", doc! { "fileMeta.transferred": transferred as i64 });
        }

        self.messages()
            .update_one(doc! { "ownerId": owner_id, "msgId": msg_id }, update)
            .await?;

        Ok(())
    }

    /// 按 fileId 定位一条**出向**文件消息，返回 `msgId` 与当前 `fileMeta.state`。
    ///
    /// 用途：发送方在 `FILE_DONE` 后按"乐观态 done"收尾并摘除在途表（发送循环），
    /// 接收方随后校验失败回的 `FILE_ERROR` 在内存里扑空——只能回库里按 fileId 找。
    /// fileId 进程内唯一（发送前与三张在途表比对过），再限定 out 方向，命中必然唯一。
    pub async fn find_outgoing_file_msg(
        &self,
        owner_id: &str,
        conv_id: &str,
        file_id: u32,
    ) -> Result<Option<FoundFileMsg>, StoreError> {
        let found = self
            .messages()
            .find_one(doc! {
                "ownerId": owner_id,
                "convId": conv_id,
                "direction": "out",
                "fileMeta.fileId": file_id,
            })
            .await?;

        let Some(document) = found else {
            return Ok(None);
        };

        Ok(Some(FoundFileMsg {
            msg_id: document.get_str("msgId").unwrap_or_default().to_owned(),
            state: document
                .get_document("fileMeta")
                .ok()
                .and_then(|meta| meta.get_str("state").ok())
                .unwrap_or_default()
                .to_owned(),
        }))
    }

    // -----------------------------------------------------------------------
    // 闪照（T4.7–T4.9）
    // -----------------------------------------------------------------------

    /// 某条消息是否**已焚毁**。
    ///
    /// 用于重投幂等：已焚毁的 `msgId` 再收到只回 `ACK`、不改库。
    /// 这一步必须在 `insert_message` 去重**之前**做——唯一索引只能拦住"已存在"，
    /// 拦不住"存在但已被清空"，那样重投会把一条空的闪照重新上屏。
    pub async fn is_burned(&self, owner_id: &str, msg_id: &str) -> Result<bool, StoreError> {
        let found = self
            .messages()
            .count_documents(doc! {
                "ownerId": owner_id,
                "msgId": msg_id,
                "burnedAt": { "$exists": true },
            })
            .await?;

        Ok(found > 0)
    }

    /// 取一条闪照的解密材料与当前状态。焚毁后 `enc` 为空。
    pub async fn burn_payload(
        &self,
        owner_id: &str,
        msg_id: &str,
    ) -> Result<Option<StoredBurn>, StoreError> {
        let found = self
            .messages()
            .find_one(doc! { "ownerId": owner_id, "msgId": msg_id })
            .await?;

        let Some(document) = found else {
            return Ok(None);
        };

        let Some(burn) = burn_meta_from_document(&document) else {
            // 不是闪照：调用方按"没有可揭开的内容"处理。
            return Ok(None);
        };

        Ok(Some(StoredBurn {
            msg_id: document.get_str("msgId").unwrap_or_default().to_owned(),
            msg_type: document.get_str("type").unwrap_or("text").to_owned(),
            name: document
                .get_document("fileMeta")
                .ok()
                .and_then(|meta| meta.get_str("name").ok())
                .map(str::to_owned),
            reveal_sec: burn.reveal_sec,
            enc: burn.enc,
            burned_at: burn.burned_at,
            local_path: document
                .get_document("fileMeta")
                .ok()
                .and_then(|meta| meta.get_str("localPath").ok())
                .map(str::to_owned),
        }))
    }

    /// 焚毁一条闪照：置 `burnedAt`、`status=burned`、清 `content`。
    ///
    /// **故意不动 `enc` 与 `fileMeta.localPath`**：磁盘密文由调用方删，
    /// 删成功后再调 [`Self::clear_burn_residue`]。这样"文件被占用、删不掉"时
    /// 还留着下次启动重试的线索（protocol §8.4）——
    /// 如果这里顺手把路径清了，那份密文就永远没人知道该删。
    ///
    /// 返回旧文档里的密文路径，调用方负责删文件；已经焚毁过的返回 `None`（幂等）。
    ///
    /// 用 `find_one_and_update` 一次完成"读旧值 + 改"，而不是先 `find` 再 `update`：
    /// 两次往返之间可能被另一个窗口的焚毁插进来，那时第二次读到的 `localPath` 已经是空的，
    /// 磁盘密文就永远删不掉了。
    pub async fn burn_message(
        &self,
        owner_id: &str,
        msg_id: &str,
    ) -> Result<Option<BurnCleanup>, StoreError> {
        let before = self
            .messages()
            .find_one_and_update(
                doc! {
                    "ownerId": owner_id,
                    "msgId": msg_id,
                    "burn": true,
                    // 只烧还没烧过的：重复调用不再改 `burnedAt`（否则倒计时结束时
                    // 连点两下会把时间戳推后，看起来像"焚毁失败"）。
                    "burnedAt": { "$exists": false },
                },
                doc! {
                    "$set": {
                        "burnedAt": mongodb::bson::DateTime::from_millis(now_millis()),
                        "status": "burned",
                        "content": "",
                    }
                },
            )
            .with_options(
                mongodb::options::FindOneAndUpdateOptions::builder()
                    .return_document(mongodb::options::ReturnDocument::Before)
                    .build(),
            )
            .await?;

        Ok(before.map(|document| BurnCleanup {
            msg_id: document.get_str("msgId").unwrap_or_default().to_owned(),
            local_path: document
                .get_document("fileMeta")
                .ok()
                .and_then(|meta| meta.get_str("localPath").ok())
                .map(str::to_owned),
        }))
    }

    /// 发送方：`ACK` 到了（或超时放弃）→ 本地只留占位。
    ///
    /// 发送方从未落过明文（发出即焚），这里只是把状态推进到 `burned` 并打上时间戳，
    /// 让气泡显示"闪照已发送（不可查看）"而不是"发送中"。
    pub async fn mark_burned(
        &self,
        owner_id: &str,
        msg_id: &str,
        status: MessageStatus,
    ) -> Result<(), StoreError> {
        self.messages()
            .update_one(
                doc! { "ownerId": owner_id, "msgId": msg_id },
                doc! {
                    "$set": {
                        "status": status.as_str(),
                        "burnedAt": mongodb::bson::DateTime::from_millis(now_millis()),
                        "content": "",
                    }
                },
            )
            .await?;

        Ok(())
    }

    /// 超过 24 小时仍未查看的闪照（分页，一次 `limit` 条）。
    ///
    /// 分页不是洁癖：一个有几千条历史的库上 `find` 全表会把启动拖到十几秒，
    /// 而用户看到的只是"程序卡了一下"。
    pub async fn expired_burns(
        &self,
        owner_id: &str,
        cutoff_ms: i64,
        limit: i64,
    ) -> Result<Vec<BurnCleanup>, StoreError> {
        let mut cursor = self
            .messages()
            .find(doc! {
                "ownerId": owner_id,
                "burn": true,
                "burnedAt": { "$exists": false },
                "ts": { "$lt": mongodb::bson::DateTime::from_millis(cutoff_ms) },
            })
            .sort(doc! { "ts": 1 })
            .limit(limit)
            .await?;

        let mut items = Vec::new();
        while cursor.advance().await? {
            let document = cursor.deserialize_current()?;
            items.push(BurnCleanup {
                msg_id: document.get_str("msgId").unwrap_or_default().to_owned(),
                local_path: document
                    .get_document("fileMeta")
                    .ok()
                    .and_then(|meta| meta.get_str("localPath").ok())
                    .map(str::to_owned),
            });
        }

        Ok(items)
    }

    /// 已焚毁但密文还没删掉的记录（上次删文件失败，启动时重试）。
    ///
    /// 这是 protocol §8.4 那条"文件被占用 → 下次启动重试"的落点：
    /// 库先改成功、文件删失败时，`enc` 与 `localPath` 会留在文档里。
    pub async fn pending_burn_cleanup(
        &self,
        owner_id: &str,
        limit: i64,
    ) -> Result<Vec<BurnCleanup>, StoreError> {
        let mut cursor = self
            .messages()
            .find(doc! {
                "ownerId": owner_id,
                "burn": true,
                "burnedAt": { "$exists": true },
                "$or": [
                    { "enc": { "$exists": true } },
                    { "fileMeta.localPath": { "$exists": true } },
                ],
            })
            .limit(limit)
            .await?;

        let mut items = Vec::new();
        while cursor.advance().await? {
            let document = cursor.deserialize_current()?;
            items.push(BurnCleanup {
                msg_id: document.get_str("msgId").unwrap_or_default().to_owned(),
                local_path: document
                    .get_document("fileMeta")
                    .ok()
                    .and_then(|meta| meta.get_str("localPath").ok())
                    .map(str::to_owned),
            });
        }

        Ok(items)
    }

    /// 清掉已焚毁记录里残留的 `enc` / `localPath`（文件删掉之后调）。
    pub async fn clear_burn_residue(&self, owner_id: &str, msg_id: &str) -> Result<(), StoreError> {
        self.messages()
            .update_one(
                doc! { "ownerId": owner_id, "msgId": msg_id },
                doc! { "$unset": { "enc": "", "fileMeta.localPath": "" } },
            )
            .await?;

        Ok(())
    }
}

/// 一条闪照的可揭开材料。
#[derive(Debug, Clone)]
pub struct StoredBurn {
    /// 幂等键。
    pub msg_id: String,
    /// `text` / `image` / `file`。
    pub msg_type: String,
    /// 原始文件名（图片闪照用来推断 mime）。
    pub name: Option<String>,
    /// 揭开时长（秒）。
    pub reveal_sec: Option<u8>,
    /// 解密材料；已焚毁为 `None`。
    pub enc: Option<EncBlob>,
    /// 焚毁时间（毫秒）；`None` = 还没看过。
    pub burned_at: Option<i64>,
    /// 图片闪照的密文路径。
    pub local_path: Option<String>,
}

/// 焚毁时需要清理的磁盘位置。
#[derive(Debug, Clone)]
pub struct BurnCleanup {
    /// 幂等键。
    pub msg_id: String,
    /// 密文文件路径（图片闪照）；文字闪照为 `None`。
    pub local_path: Option<String>,
}

/// 当前毫秒时间戳。
fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0)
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
        msg_type: document.get_str("type").unwrap_or("text").to_owned(),
        file_meta: document
            .get_document("fileMeta")
            .ok()
            .and_then(file_meta_from_bson),
        burn_meta: burn_meta_from_document(document),
    }
}

/// 从消息文档还原闪照元数据。`burn != true` 时返回 `None`。
fn burn_meta_from_document(document: &Document) -> Option<BurnMeta> {
    if !document.get_bool("burn").unwrap_or(false) {
        return None;
    }

    Some(BurnMeta {
        burned_at: document
            .get_datetime("burnedAt")
            .map(|value| value.timestamp_millis())
            .ok(),
        reveal_sec: match document.get("revealSec") {
            Some(Bson::Int32(value)) => u8::try_from(*value).ok(),
            Some(Bson::Int64(value)) => u8::try_from(*value).ok(),
            _ => None,
        },
        enc: document.get_document("enc").ok().and_then(enc_from_bson),
    })
}

/// [`EncBlob`] → BSON 子文档。字段名与 data-model §3.1 一致。
fn enc_to_bson(enc: &EncBlob) -> Document {
    let mut document = doc! {
        "alg": &enc.alg,
        "key": &enc.key,
        "iv": &enc.iv,
        "len": enc.len,
    };
    if let Some(cipher) = &enc.cipher {
        document.insert("cipher", cipher);
    }
    document
}

/// BSON 子文档 → [`EncBlob`]。缺 key/iv 时返回 `None`：
/// 没有解密材料的 `enc` 等同于"解不开"，留着它只会让界面显示"闪照"却永远打不开。
fn enc_from_bson(document: &Document) -> Option<EncBlob> {
    let key = document.get_str("key").ok()?.to_owned();
    let iv = document.get_str("iv").ok()?.to_owned();
    if key.is_empty() || iv.is_empty() {
        return None;
    }

    Some(EncBlob {
        alg: document.get_str("alg").unwrap_or("A256GCM").to_owned(),
        cipher: document.get_str("cipher").ok().map(str::to_owned),
        key,
        iv,
        len: match document.get("len") {
            Some(Bson::Int32(value)) => i64::from(*value),
            Some(Bson::Int64(value)) => *value,
            _ => 0,
        },
    })
}

/// [`FileMeta`] → BSON 子文档。字段名与 data-model §3.1 逐字一致（驼峰）。
/// 软删除的更新文档：打标记 + 清空一切内容字段。
///
/// 保留 `msgId` / `convId` / `ts`：前两个维持幂等（同一条重传仍然"已存在"），
/// `ts` 让摘要重算与排序照常工作——删掉时间戳会让剩下的消息顺序错乱。
fn delete_mark() -> Document {
    doc! {
        "$set": { "deleted": true, "content": "" },
        "$unset": {
            "enc": "",
            "fileMeta": "",
            "burnedAt": "",
            "revealSec": "",
        },
    }
}

/// 从消息文档重建列表预览。
///
/// 口径与发送时的 `preview_of` 一致（取 40 字、换行压成空格），文件与闪照另加前缀——
/// 文件消息的 `content` 是空串，不特殊处理的话预览会变成一个空白行。
fn preview_of_document(document: &Document) -> String {
    if let Ok(meta) = document.get_document("fileMeta") {
        let name = meta.get_str("name").unwrap_or("文件");
        return format!("[文件] {name}");
    }

    if document.get_bool("burn").unwrap_or(false) {
        return "[闪照]".to_owned();
    }

    let content = document.get_str("content").unwrap_or_default();
    content
        .chars()
        .take(40)
        .collect::<String>()
        .replace('\n', " ")
}

fn file_meta_to_bson(meta: &FileMeta) -> Document {
    let mut document = doc! {
        "name": &meta.name,
        "size": meta.size as i64,
        "sha256": &meta.sha256,
        "chunkSize": meta.chunk_size,
        "fileId": meta.file_id,
        "state": &meta.state,
        "transferred": meta.transferred as i64,
    };

    if let Some(reason) = &meta.reason {
        document.insert("reason", reason);
    }
    if let Some(local_path) = &meta.local_path {
        document.insert("localPath", local_path);
    }

    document
}

/// BSON 子文档 → [`FileMeta`]。缺字段按 0 / 空处理，不因一条畸形文档丢整页历史。
fn file_meta_from_bson(document: &Document) -> Option<FileMeta> {
    let get_u64 = |key: &str| -> u64 {
        match document.get(key) {
            Some(Bson::Int64(value)) => (*value).max(0) as u64,
            Some(Bson::Int32(value)) => (*value).max(0) as u64,
            _ => 0,
        }
    };

    let name = document.get_str("name").unwrap_or_default().to_owned();
    if name.is_empty() {
        // 没有名字的 fileMeta 无法渲染，按缺失处理而不是造一个空卡片。
        return None;
    }

    Some(FileMeta {
        name,
        size: get_u64("size"),
        sha256: document.get_str("sha256").unwrap_or_default().to_owned(),
        chunk_size: u32::try_from(get_u64("chunkSize")).unwrap_or(0),
        file_id: u32::try_from(get_u64("fileId")).unwrap_or(0),
        state: document.get_str("state").unwrap_or("failed").to_owned(),
        reason: document.get_str("reason").ok().map(str::to_owned),
        transferred: get_u64("transferred"),
        local_path: document.get_str("localPath").ok().map(str::to_owned),
    })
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
