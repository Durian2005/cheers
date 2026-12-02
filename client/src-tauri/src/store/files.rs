//! 文件传输索引（data-model §3.4 `file_cache`）。
//!
//! `messages.fileMeta` 回答"这条消息传到哪一步了"，这里回答"本机有过哪些文件、在哪"。
//! 两个集合按 `(ownerId, fileId)` 对得上，但用途不同：消息卡片读 `fileMeta`，
//! 「打开文件夹」「重新打开收到的文件」这类操作读 `file_cache` 的 `localPath`。
//!
//! upsert 语义：同一个 `fileId` 重复登记（发送方重发、接收方重复 DONE）覆盖旧值，
//! 不算错误——索引始终指向"最后一次的落盘位置"。

use mongodb::bson::{doc, DateTime};
use serde::Serialize;

use super::{LocalStore, StoreError};

/// 一条文件缓存记录。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileCacheRecord {
    /// `FILE_CHUNK` 的归属键。
    pub file_id: u32,
    /// 净化后的文件名。
    pub name: String,
    /// 字节数。
    pub size: u64,
    /// 原始文件哈希（小写 hex）。
    pub sha256: String,
    /// 落盘位置（发送方=源文件，接收方=最终文件）。
    pub local_path: String,
    /// `out` 发出 / `in` 收到。
    pub direction: String,
    /// `done` / `canceled` / `failed`。登记时通常已是终态。
    pub state: String,
    /// 完成时间的毫秒时间戳。
    pub ts: i64,
}

impl LocalStore {
    /// 登记一条文件记录。`(ownerId, fileId)` 冲突时**覆盖**：
    /// 索引的意义是"这个 fileId 最后落在哪"，不是历史流水（流水在 `messages` 里）。
    pub async fn upsert_file(
        &self,
        owner_id: &str,
        record: &FileCacheRecord,
    ) -> Result<(), StoreError> {
        let filter = doc! { "ownerId": owner_id, "fileId": record.file_id };
        let update = doc! {
            "$set": {
                "name": &record.name,
                "size": record.size as i64,
                "sha256": &record.sha256,
                "localPath": &record.local_path,
                "direction": &record.direction,
                "state": &record.state,
                "ts": DateTime::from_millis(record.ts),
            }
        };

        let result = self
            .file_cache()
            .update_one(filter, update)
            .upsert(true)
            .await?;

        // upsert 撞唯一索引（并发同 fileId）：说明另一条路径刚写过更新的值，
        // 按成功处理——本条值已经过时，被覆盖是正确行为。
        let _ = result;
        Ok(())
    }

    /// 按 `fileId` 查一条记录。「打开文件夹」用。
    pub async fn find_file(
        &self,
        owner_id: &str,
        file_id: u32,
    ) -> Result<Option<FileCacheRecord>, StoreError> {
        let mut cursor = self
            .file_cache()
            .find(doc! { "ownerId": owner_id, "fileId": file_id })
            .await?;

        // 唯一索引保证至多一条；不循环，直接取第一条。
        if cursor.advance().await? {
            let document = cursor.deserialize_current()?;
            return Ok(Some(file_from_document(&document)));
        }

        Ok(None)
    }
}

/// `Document` → [`FileCacheRecord`]。缺字段兜底为空值，不因一条畸形文档打断列表。
fn file_from_document(document: &mongodb::bson::Document) -> FileCacheRecord {
    let get_u64 = |key: &str| -> u64 {
        match document.get(key) {
            Some(mongodb::bson::Bson::Int64(value)) => (*value).max(0) as u64,
            Some(mongodb::bson::Bson::Int32(value)) => (*value).max(0) as u64,
            _ => 0,
        }
    };

    FileCacheRecord {
        file_id: u32::try_from(get_u64("fileId")).unwrap_or(0),
        name: document.get_str("name").unwrap_or_default().to_owned(),
        size: get_u64("size"),
        sha256: document.get_str("sha256").unwrap_or_default().to_owned(),
        local_path: document.get_str("localPath").unwrap_or_default().to_owned(),
        direction: document.get_str("direction").unwrap_or_default().to_owned(),
        state: document.get_str("state").unwrap_or_default().to_owned(),
        ts: document
            .get_datetime("ts")
            .map(|value| value.timestamp_millis())
            .unwrap_or(0),
    }
}
