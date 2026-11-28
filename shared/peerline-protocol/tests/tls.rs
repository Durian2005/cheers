//! 客户端 TLS 的验收：指纹匹配才握手，其余一律失败。
//!
//! 用例与 `docs/tasks/M0.md` T0.5 的表格对应。全部在 `tokio::io::duplex` 上完成，
//! 不占端口、不依赖网络，CI 上可复现。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use peerline_protocol::identity::Identity;
use peerline_protocol::tls::{
    build_client_config, build_client_config_tofu, peer_fingerprint, TlsError,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, ServerConfig, SupportedProtocolVersion};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::{TlsAcceptor, TlsConnector};

/// 每个用例独立目录，`Drop` 时清理。
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("系统时间早于 1970")
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("peerline-tls-{tag}-{}-{nanos}", std::process::id()));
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

fn key_material(identity: &Identity) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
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

fn server_config(
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
    versions: Option<&[&'static SupportedProtocolVersion]>,
) -> Arc<ServerConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ServerConfig::builder_with_provider(provider);

    let builder = match versions {
        Some(versions) => builder
            .with_protocol_versions(versions)
            .expect("协议版本不受支持"),
        None => builder
            .with_safe_default_protocol_versions()
            .expect("默认协议版本不可用"),
    };

    Arc::new(
        builder
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .expect("服务端证书与私钥不匹配"),
    )
}

/// 在内存管道上完成一次握手 + 一次往返；返回客户端的错误（若有）。
async fn try_handshake(client: ClientConfig, server: Arc<ServerConfig>) -> std::io::Result<()> {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);

    let acceptor = TlsAcceptor::from(server);
    let server_task = tokio::spawn(async move {
        let mut stream = acceptor.accept(server_io).await?;
        stream.write_all(b"pong").await?;
        stream.shutdown().await?;
        Ok::<(), std::io::Error>(())
    });

    let connector = TlsConnector::from(Arc::new(client));
    let server_name = ServerName::try_from("localhost").expect("localhost 不是合法 SNI");

    let client_result = async {
        let mut stream = connector.connect(server_name, client_io).await?;
        let mut buf = [0u8; 4];
        stream.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"pong", "服务端应回 pong");
        Ok::<(), std::io::Error>(())
    }
    .await;

    // 无论客户端成败都等服务端收敛：失败时对端会读到 EOF，accept 会返回错误。
    let server_result = tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("服务端任务超时")
        .expect("服务端任务 panic");

    client_result?;
    server_result?;
    Ok(())
}

#[tokio::test]
async fn handshake_succeeds_with_matching_fingerprint() {
    let dir = TempDir::new("match");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (cert, key) = key_material(&identity);

    let client = build_client_config(identity.fingerprint()).expect("指纹合法");

    try_handshake(client, server_config(cert, key, None))
        .await
        .expect("指纹匹配时应握手成功");
}

/// TLS 1.2 会走 `verify_tls12_signature`；成功说明签名校验没有被写成 `Ok(())` 而失效。
#[tokio::test]
async fn handshake_succeeds_over_tls12() {
    let dir = TempDir::new("tls12");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (cert, key) = key_material(&identity);

    let client = build_client_config(identity.fingerprint()).expect("指纹合法");
    let server = server_config(cert, key, Some(&[&rustls::version::TLS12]));

    try_handshake(client, server)
        .await
        .expect("TLS 1.2 下指纹匹配应握手成功");
}

#[tokio::test]
async fn handshake_fails_when_one_hex_digit_changed() {
    let dir = TempDir::new("mismatch");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (cert, key) = key_material(&identity);

    let mut wrong = identity.fingerprint().to_owned();
    let last = wrong.pop().expect("指纹不应为空");
    wrong.push(if last == '0' { '1' } else { '0' });

    let client = build_client_config(&wrong).expect("改一位后仍是合法格式");

    let error = try_handshake(client, server_config(cert, key, None))
        .await
        .expect_err("指纹不匹配必须握手失败");

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
}

#[tokio::test]
async fn handshake_fails_when_server_uses_another_certificate() {
    let expected_dir = TempDir::new("expected");
    let actual_dir = TempDir::new("actual");
    let expected = Identity::load_or_create(expected_dir.path()).expect("生成身份失败");
    let actual = Identity::load_or_create(actual_dir.path()).expect("生成身份失败");

    // 期望的是 B 的指纹，服务端出示的却是 A 的证书。
    let client = build_client_config(expected.fingerprint()).expect("指纹合法");
    let (cert, key) = key_material(&actual);

    let error = try_handshake(client, server_config(cert, key, None))
        .await
        .expect_err("换证书后必须拒绝连接");

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn invalid_fingerprints_are_rejected_before_connecting() {
    let cases = [
        String::new(),
        "abc".to_string(),
        "a".repeat(63),
        "a".repeat(65),
        "A".repeat(64),
        "g".repeat(64),
    ];

    for case in cases {
        match build_client_config(&case) {
            Err(TlsError::InvalidFingerprint(_)) => {}
            other => panic!("{case:?} 应被判为非法指纹，实际是 {other:?}"),
        }
    }
}

#[test]
fn peer_fingerprint_requires_a_certificate() {
    let dir = TempDir::new("fingerprint");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (cert, _) = key_material(&identity);

    assert_eq!(peer_fingerprint(None), None);
    assert_eq!(peer_fingerprint(Some(&[])), None);
    assert_eq!(
        peer_fingerprint(Some(std::slice::from_ref(&cert))).as_deref(),
        Some(identity.fingerprint())
    );
}

/// TOFU 配置是"先握手、后认人"：接受未知证书，但必须能把指纹报出来。
/// 客户端据此落库；下次连接换回 `build_client_config` 的严格模式。
#[tokio::test]
async fn tofu_config_accepts_unknown_cert_and_reports_fingerprint() {
    let dir = TempDir::new("tofu");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (cert, key) = key_material(&identity);

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let acceptor = TlsAcceptor::from(server_config(cert, key, None));
    let server_task = tokio::spawn(async move {
        let mut stream = acceptor.accept(server_io).await?;
        stream.write_all(b"pong").await?;
        stream.shutdown().await
    });

    let client = build_client_config_tofu().expect("TOFU 配置应能构建");
    let connector = TlsConnector::from(Arc::new(client));
    let mut stream = connector
        .connect(
            ServerName::try_from("localhost").expect("localhost 不是合法 SNI"),
            client_io,
        )
        .await
        .expect("TOFU 配置应接受未知证书");

    let observed = peer_fingerprint(stream.get_ref().1.peer_certificates())
        .expect("握手后应能取到对端证书指纹");
    assert_eq!(
        observed,
        identity.fingerprint(),
        "TOFU 报出的指纹必须与证书真实指纹一致"
    );

    let mut buf = [0u8; 4];
    stream.read_exact(&mut buf).await.expect("应收到服务端数据");
    assert_eq!(&buf, b"pong");

    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("服务端任务超时")
        .expect("服务端任务 panic")
        .expect("服务端写回应失败");
}
