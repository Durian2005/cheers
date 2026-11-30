//! 端到端测试的公共工具。`tests/` 下每个文件是独立 crate，不能互相引用，
//! 共享部分集中在这里（`mod common;`）。

#![allow(dead_code)] // 各测试文件只用到其中一部分工具

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use peerline_protocol::identity::Identity;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;

// io::Error 的便捷构造留在需要它的测试里就地写。

/// 测试专用临时目录，Drop 时整体删除。
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("系统时间早于 1970")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "peerline-ctrl-{tag}-{}-{nanos}",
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
