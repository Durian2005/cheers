//! 控制通道的端到端测试：真的起一个本地 TLS 服务端，走真的握手与帧收发。
//!
//! 不 mock：T0.8 要验的就是"两个实现能不能对上"。用回环端口而不是 `duplex`，
//! 因为这里同时要覆盖 TCP 建连、指纹落盘与错误码映射。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use peerline_client_lib::net::ctrl::{ping, CtrlError};
use peerline_client_lib::trust::{TrustDecision, TrustStore};
use peerline_protocol::frame::{read_frame, write_frame, Header};
use peerline_protocol::identity::Identity;
use peerline_protocol::msg::{ControlMsg, Empty};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

/// 服务端在这次连接里看到了什么。用来断言"没握手成功时一个业务帧都不发"。
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// 收到 PING 并回了 PONG。
    Ping,
    /// 握手成功但没等到 PING（对端提前关了）。
    NoPing,
    /// 握手就失败了（客户端拒绝证书）。
    HandshakeFailed,
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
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

fn server_config(identity: &Identity) -> Arc<ServerConfig> {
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

/// 起一个本地服务端处理 `accepts` 次连接，返回实际端口与可等待的判据。
///
/// 先在测试线程里 bind（这样端口立刻可知），再把 listener 交给任务，
/// 避免"任务里 bind 完再回传端口"的跨线程竞态。
async fn start_server(
    identity: &Identity,
    accepts: usize,
) -> (String, tokio::task::JoinHandle<io::Result<Vec<Verdict>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定回环端口失败");
    let addr = listener.local_addr().expect("读取本地地址失败").to_string();

    let acceptor = TlsAcceptor::from(server_config(identity));

    let handle = tokio::spawn(async move {
        let mut verdicts = Vec::with_capacity(accepts);

        for _ in 0..accepts {
            let (tcp, _) = listener.accept().await?;

            let mut stream = match acceptor.accept(tcp).await {
                Ok(stream) => stream,
                // 客户端拒绝证书时，服务端收到 alert：握手失败是预期结果之一
                Err(_) => {
                    verdicts.push(Verdict::HandshakeFailed);
                    continue;
                }
            };

            match read_frame(&mut stream).await {
                Ok((header, _body)) => {
                    assert_eq!(header.ty, 18, "客户端第一帧必须是 PING(18)");

                    let pong = ControlMsg::Pong(Empty {});
                    let payload = pong.encode().expect("PONG 编码失败");
                    write_frame(
                        &mut stream,
                        Header::new(pong.ty(), payload.len() as u32),
                        &payload,
                    )
                    .await?;
                    verdicts.push(Verdict::Ping);
                }
                Err(_) => verdicts.push(Verdict::NoPing),
            }
        }

        Ok(verdicts)
    });

    (addr, handle)
}

#[tokio::test]
async fn first_ping_records_fingerprint_and_second_one_matches() {
    let dir = TempDir::new("tofu");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (addr, server) = start_server(&identity, 2).await;

    let store_path = dir.path().join("known_hosts.json");
    let mut store = TrustStore::open(&store_path).expect("空存储应能打开");

    let first = ping(&addr, &mut store).await.expect("首次探测应成功");
    assert_eq!(first.fingerprint, identity.fingerprint());
    assert!(first.first_seen, "第一次见必须是 FirstSeen");
    assert!(store_path.is_file(), "首次连接必须把指纹落盘");

    let second = ping(&addr, &mut store).await.expect("第二次探测应成功");
    assert!(!second.first_seen, "第二次不应再记录");
    assert_eq!(second.fingerprint, first.fingerprint);
    assert!(
        second.rtt_ms < Duration::from_secs(3).as_millis() as u64,
        "RTT 不应超过超时阈值"
    );

    let verdicts = tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .expect("服务端任务超时")
        .expect("服务端任务 panic")
        .expect("服务端 IO 失败");
    assert_eq!(verdicts, vec![Verdict::Ping, Verdict::Ping]);
}

#[tokio::test]
async fn stored_fingerprint_mismatch_fails_before_sending_anything() {
    let dir = TempDir::new("mismatch");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let (addr, server) = start_server(&identity, 1).await;

    let store_path = dir.path().join("known_hosts.json");
    let mut store = TrustStore::open(&store_path).expect("空存储应能打开");

    // 预置一个格式合法但错误的指纹，模拟"服务端换了证书"或"被冒充"
    let wrong = "0".repeat(64);
    assert_eq!(
        store.decide(&addr, &wrong).expect("预置记录失败"),
        TrustDecision::FirstSeen
    );

    let err = ping(&addr, &mut store)
        .await
        .expect_err("指纹不一致时必须失败");
    assert_eq!(err.code(), "tls_fingerprint_mismatch");
    assert!(matches!(err, CtrlError::FingerprintMismatch));

    let verdicts = tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .expect("服务端任务超时")
        .expect("服务端任务 panic")
        .expect("服务端 IO 失败");

    // 关键断言：握手被拒时，服务端一个业务帧都不该收到
    assert!(
        !verdicts.contains(&Verdict::Ping),
        "指纹不符时不应发送 PING，实际收到 {verdicts:?}"
    );
}
