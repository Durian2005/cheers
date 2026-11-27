//! 本机身份的验收：生成、幂等、损坏时明确报错、指纹算法。

use std::fs;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use peerline_protocol::identity::{Identity, IdentityError, CERT_FILE, KEY_FILE};
use sha2::{Digest, Sha256};

/// 每个用例独立目录，`Drop` 时清理。
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("系统时间早于 1970")
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("peerline-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).expect("创建临时目录失败");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn creates_then_reloads_without_regenerating() {
    let dir = TempDir::new("identity-reload");
    let first = Identity::load_or_create(dir.path()).expect("首次生成失败");

    let cert_path = dir.path().join(CERT_FILE);
    let key_path = dir.path().join(KEY_FILE);
    assert!(cert_path.is_file(), "应生成 cert.pem");
    assert!(key_path.is_file(), "应生成 key.pem");

    assert_eq!(first.fingerprint().len(), 64);
    assert!(
        first
            .fingerprint()
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
        "指纹必须是 64 位小写 hex，实际 {}",
        first.fingerprint()
    );
    assert!(first.cert_pem().starts_with("-----BEGIN CERTIFICATE-----"));
    assert!(first.key_pem().starts_with("-----BEGIN PRIVATE KEY-----"));

    let cert_before = fs::read(&cert_path).expect("读取 cert.pem 失败");
    let key_before = fs::read(&key_path).expect("读取 key.pem 失败");

    let second = Identity::load_or_create(dir.path()).expect("二次加载失败");

    assert_eq!(
        first.fingerprint(),
        second.fingerprint(),
        "重复加载不能换证书"
    );
    assert_eq!(
        cert_before,
        fs::read(&cert_path).expect("读取 cert.pem 失败")
    );
    assert_eq!(key_before, fs::read(&key_path).expect("读取 key.pem 失败"));
}

#[test]
fn deleting_directory_changes_fingerprint() {
    let dir = TempDir::new("identity-reset");
    let first = Identity::load_or_create(dir.path()).expect("首次生成失败");

    fs::remove_dir_all(dir.path()).expect("删除身份目录失败");
    let second = Identity::load_or_create(dir.path()).expect("重新生成失败");

    assert_ne!(
        first.fingerprint(),
        second.fingerprint(),
        "删目录应等于重置身份"
    );
}

#[test]
fn partial_state_is_an_error_not_a_silent_regenerate() {
    let dir = TempDir::new("identity-partial");
    Identity::load_or_create(dir.path()).expect("首次生成失败");

    fs::remove_file(dir.path().join(KEY_FILE)).expect("删除 key.pem 失败");

    let error = Identity::load_or_create(dir.path()).expect_err("只剩证书时必须报错");
    assert!(
        matches!(error, IdentityError::Incomplete(..)),
        "期望 Incomplete，实际是 {error:?}"
    );

    // 没有悄悄重建：证书文件还在，再次调用仍然报错。
    assert!(dir.path().join(CERT_FILE).is_file(), "证书不应被删除");
    assert!(
        Identity::load_or_create(dir.path()).is_err(),
        "不完整状态不能被自动修复"
    );
}

#[test]
fn corrupt_certificate_is_reported() {
    let dir = TempDir::new("identity-corrupt");
    Identity::load_or_create(dir.path()).expect("首次生成失败");

    fs::write(dir.path().join(CERT_FILE), b"not a pem").expect("写入损坏内容失败");

    let error = Identity::load_or_create(dir.path()).expect_err("损坏的证书必须报错");
    assert!(
        matches!(
            error,
            IdentityError::MissingCertificate | IdentityError::Corrupt(_)
        ),
        "期望 MissingCertificate / Corrupt，实际是 {error:?}"
    );

    // 文件仍是损坏内容，没有被静默覆盖。
    assert_eq!(
        fs::read(dir.path().join(CERT_FILE)).expect("读取失败"),
        b"not a pem"
    );
}

#[test]
fn fingerprint_is_sha256_of_der() {
    let dir = TempDir::new("identity-fingerprint");
    let identity = Identity::load_or_create(dir.path()).expect("首次生成失败");

    let pem = fs::read_to_string(dir.path().join(CERT_FILE)).expect("读取 cert.pem 失败");
    let mut reader = BufReader::new(pem.as_bytes());
    let der = rustls_pemfile::certs(&mut reader)
        .next()
        .expect("cert.pem 里没有证书")
        .expect("证书解析失败");

    let expected = hex::encode(Sha256::digest(der.as_ref()));
    assert_eq!(identity.fingerprint(), expected);
}
