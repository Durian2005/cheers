//! 本地库（`im_client`）：连接、集合与索引。
//!
//! 与用户数据无关的东西一概不放这儿——本地库只存**这个账号在本机看到过什么**：
//! 消息、会话摘要、设置、文件缓存（data-model §3）。
//!
//! 三条纪律：
//!
//! 1. **连不上不是致命错误**。本机没起 mongod 时，客户端仍应能登录、加好友、看谁在线，
//!    只是历史不可用。所以连接超时压到 2 秒（MongoDB 默认 30 秒会让人以为程序挂了）。
//! 2. **索引在启动时确保存在**，不靠脚本。本地库随安装走，没人会记得跑脚本。
//! 3. **`ownerId` 由服务端确认的登录身份决定**，不接受前端传参（FR-A3：换账号必须看不到上一个账号的数据）。

pub mod files;
pub mod local;
pub mod settings;

use std::time::Duration;

use mongodb::bson::doc;
use mongodb::options::{ClientOptions, IndexOptions};
use mongodb::{Client, Collection, Database, IndexModel};

/// 消息集合。
pub const COLL_MESSAGES: &str = "messages";

/// 会话摘要集合。
pub const COLL_CONVERSATIONS: &str = "conversations";

/// 文件传输索引集合（data-model §3.4）。
pub const COLL_FILE_CACHE: &str = "file_cache";

/// 本机设置集合（data-model §3.3）。
pub const COLL_SETTINGS: &str = "settings";

/// 本地库错误。
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// 连接不上（本机没起 mongod、连接串写错）。调用方据此降级"历史不可用"。
    #[error("本地库不可用：{0}")]
    Unavailable(String),

    /// 具体读写失败。
    #[error("本地库操作失败：{0}")]
    Mongo(#[from] mongodb::error::Error),
}

/// 本地库句柄。持有 `Database`，克隆极轻（驱动内部是 Arc）。
#[derive(Clone)]
pub struct LocalStore {
    db: Database,
}

impl LocalStore {
    /// 连接本地库。
    ///
    /// 超时压到 2 秒：本机没起 mongod 时 MongoDB 驱动默认会选 30 秒，
    /// 界面表现为"启动卡住"，而实际原因只是本地历史库不可用。
    pub async fn connect(uri: &str, db_name: &str) -> Result<Self, StoreError> {
        let mut options = ClientOptions::parse(uri)
            .await
            .map_err(|err| StoreError::Unavailable(err.to_string()))?;

        options.app_name = Some("PeerLine".to_owned());
        options.server_selection_timeout = Some(Duration::from_secs(2));
        options.connect_timeout = Some(Duration::from_secs(2));

        let client = Client::with_options(options)
            .map_err(|err| StoreError::Unavailable(err.to_string()))?;

        // 真正探一次：`with_options` 是惰性的，不 ping 就要等到第一次查询才报错。
        client
            .database(db_name)
            .run_command(doc! { "ping": 1 })
            .await
            .map_err(|err| StoreError::Unavailable(err.to_string()))?;

        Ok(Self {
            db: client.database(db_name),
        })
    }

    /// 消息集合。
    pub fn messages(&self) -> Collection<mongodb::bson::Document> {
        self.db.collection(COLL_MESSAGES)
    }

    /// 会话摘要集合。
    pub fn conversations(&self) -> Collection<mongodb::bson::Document> {
        self.db.collection(COLL_CONVERSATIONS)
    }

    /// 文件传输索引集合。
    pub fn file_cache(&self) -> Collection<mongodb::bson::Document> {
        self.db.collection(COLL_FILE_CACHE)
    }

    /// 本机设置集合。
    pub fn settings(&self) -> Collection<mongodb::bson::Document> {
        self.db.collection(COLL_SETTINGS)
    }

    /// 删除整个本地库。
    ///
    /// 用于"清空本地数据"这类显式操作，以及测试重置。删除后同一个句柄仍可继续用
    /// （MongoDB 会按需重建集合），但**索引要重新调 [`Self::ensure_indexes`]**——
    /// 忘记重建的症状是"消息开始重复"，因为唯一的去重索引没了。
    pub async fn drop_database(&self) -> Result<(), StoreError> {
        self.db.drop().await?;
        Ok(())
    }

    /// 确保索引存在。幂等，每次启动都调一次。
    ///
    /// 两条消息索引缺一不可：
    /// - `{ownerId, msgId}` unique：去重（重复帧只回 ACK，不重复落库）；
    /// - `{ownerId, convId, ts:-1}`：按会话倒序分页。
    ///
    /// 索引**显式命名**：MongoDB 按名字判重，同名同键重复创建是幂等的；
    /// 不命名时驱动生成的名字一旦随选项变化就会多建一条，久了没人敢动。
    pub async fn ensure_indexes(&self) -> Result<(), StoreError> {
        self.messages()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "ownerId": 1, "msgId": 1 })
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .name(Some("uniq_owner_msg".to_owned()))
                            .build(),
                    )
                    .build(),
            )
            .await?;

        self.messages()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "ownerId": 1, "convId": 1, "ts": -1 })
                    .options(
                        IndexOptions::builder()
                            .name(Some("conv_ts".to_owned()))
                            .build(),
                    )
                    .build(),
            )
            .await?;

        self.conversations()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "ownerId": 1, "peerId": 1 })
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .name(Some("uniq_owner_peer".to_owned()))
                            .build(),
                    )
                    .build(),
            )
            .await?;

        // file_cache：同一文件的重复传输只留一条记录（upsert 语义在 files.rs）。
        self.file_cache()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "ownerId": 1, "fileId": 1 })
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .name(Some("uniq_owner_file".to_owned()))
                            .build(),
                    )
                    .build(),
            )
            .await?;

        // settings：一人一份。唯一索引不只是性能，它保证"改设置"永远是 update 而不是
        // 并发插入出两份，然后读的时候随机拿到其中一份（换账号后主题忽深忽浅）。
        self.settings()
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "ownerId": 1 })
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .name(Some("uniq_owner_settings".to_owned()))
                            .build(),
                    )
                    .build(),
            )
            .await?;

        Ok(())
    }
}

/// 判断错误是不是"唯一索引冲突"（E11000）。
///
/// 冲突**不是错误**：它只说明这条消息已经在库里了（网络抖动重传）。
/// 把 E11000 当异常往上抛，会把一次正常的重传变成用户可见的报错。
pub fn is_duplicate_key(err: &mongodb::error::Error) -> bool {
    matches!(
        err.kind.as_ref(),
        mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(write))
            if write.code == 11000
    )
}
