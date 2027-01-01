//! 端到端测试的公共工具。`tests/` 下每个文件是独立 crate，不能互相引用，
//! 共享部分集中在这里（`mod common;`）。

#![allow(dead_code)] // 各测试文件只用到其中一部分工具

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use peerline_client_lib::config;
use peerline_client_lib::store::LocalStore;
use peerline_protocol::identity::Identity;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;

// io::Error 的便捷构造留在需要它的测试里就地写。

/// 临时目录序号。**必须**有：不同测试是并行跑的，仅靠时间戳取名会撞。
///
/// Windows 上 `SystemTime` 的实际分辨率约 15ms（`GetSystemTimeAsFileTime`），
/// 多个测试在同一 tick 内取到相同纳秒值，于是共用同一个目录——随后其中一个先跑完
/// 触发 `Drop` 删除，另一个正在用的证书文件就报 `拒绝访问 (os error 5)`。
/// 症状是"某条用例偶发失败"，而失败信息指向身份生成，与真正的起因（目录撞名）无关。
static SEQ: AtomicU64 = AtomicU64::new(0);

/// 测试专用临时目录，Drop 时整体删除。
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("系统时间早于 1970")
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);

        let path = std::env::temp_dir().join(format!(
            "peerline-ctrl-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("创建临时目录失败");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 从身份的 PEM 中取出 rustls 需要的证书与私钥。
pub fn key_material(identity: &Identity) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
    let mut cert_reader = std::io::Cursor::new(identity.cert_pem().as_bytes());
    let cert = rustls_pemfile::certs(&mut cert_reader)
        .next()
        .expect("cert.pem 里没有证书")
        .expect("证书解析失败");

    let mut key_reader = std::io::Cursor::new(identity.key_pem().as_bytes());
    let key = rustls_pemfile::private_key(&mut key_reader)
        .expect("私钥解析失败")
        .expect("key.pem 里没有私钥");

    (cert, key)
}

/// 组装服务端 TLS 配置（无客户端认证，单向 pinning 场景）。
pub fn server_config(identity: &Identity) -> Arc<ServerConfig> {
    let (cert, key) = key_material(identity);

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("默认协议版本不可用")
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .expect("服务端证书与私钥不匹配");

    Arc::new(config)
}

/// 连接测试专用库：先清库再建索引，避免上一轮的遗留数据改变断言。
///
/// 每个用例一个独立库名：测试并行跑，共用一个库会互相看见对方的消息，
/// 症状是"偶尔多出一条"，最难查。
///
/// MongoDB 不可用时默认返回 `None`，由调用方跳过——本机没起 mongod 时，
/// 把"环境缺依赖"报成"功能坏了"会让测试跑不下去。
/// 但设了 `PEERLINE_REQUIRE_MONGO=1` 就改成 **直接 panic**：CI 会设这个变量，
/// 这样 runner 上 Mongo 万一没起来，失败发生在测试里而不是被"跳过"掩盖成假绿。
pub async fn test_store(tag: &str) -> Option<LocalStore> {
    let db = format!("im_client_test_{tag}");
    let uri = config::mongo_uri();

    let store = match LocalStore::connect(&uri, &db).await {
        Ok(store) => store,
        Err(err) => return mongo_unavailable(&uri, format!("连接失败：{err}")),
    };
    if let Err(err) = store.drop_database().await {
        return mongo_unavailable(&uri, format!("清库失败：{err}"));
    }
    if let Err(err) = store.ensure_indexes().await {
        return mongo_unavailable(&uri, format!("建索引失败：{err}"));
    }

    Some(store)
}

/// 按 `PEERLINE_REQUIRE_MONGO` 决定：允许跳过（返回 `None`）还是硬失败（panic）。
fn mongo_unavailable(uri: &str, detail: String) -> Option<LocalStore> {
    if std::env::var("PEERLINE_REQUIRE_MONGO").as_deref() == Ok("1") {
        panic!(
            "MongoDB 不可用（{uri}）：{detail}——PEERLINE_REQUIRE_MONGO=1 要求集成用例必须真实运行"
        );
    }
    None
}
