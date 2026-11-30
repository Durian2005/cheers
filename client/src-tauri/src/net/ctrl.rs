//! 控制通道的一次性探测：TCP 连接 → TLS 握手（带 TOFU）→ PING 往返。
//!
//! 三个设计约束（改动前先读 `docs/tasks/M0.md` T0.8）：
//!
//! 1. **全链路 TLS，没有明文分支**。这里不存在 `if tls_failed { 用明文重连 }` 这种代码，
//!    也没有可以把它打开的环境变量。
//! 2. **信任判断在发业务帧之前**。指纹不对就不发 PING —— 明知对方不是记录里的那个，
//!    还先打个招呼，等于免费告诉陌生人"这个地址有人在用"。
//! 3. **失败一律结构化返回，不 panic**。GUI 里 panic 等于窗口卡死，用户只会看到"点不动"。

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use peerline_protocol::frame::{read_frame, write_frame, Header};
use peerline_protocol::msg::{ControlMsg, Empty};
use peerline_protocol::tls::{build_client_config, build_client_config_tofu, peer_fingerprint};
use rustls::pki_types::ServerName;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

use crate::trust::{TrustError, TrustStore};

/// 建连超时。3 秒足够覆盖同机与局域网，又不会让界面看起来卡死。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// 握手超时。自签证书、无链校验，正常是毫秒级。
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);

/// 心跳应答超时。
pub const PING_TIMEOUT: Duration = Duration::from_secs(3);

/// 控制通道错误。每个变体都带一个稳定的 `code`，界面按 code 说话，
/// 不靠解析错误文案（文案会改，code 不会）。
#[derive(Debug, thiserror::Error)]
pub enum CtrlError {
    /// 某个阶段超时。
    #[error("{0}超时（{1:?}）")]
    Timeout(&'static str, Duration),

    /// TCP 层错误：拒绝连接、网络不可达、连接被重置。
    #[error("网络错误：{0}")]
    Io(#[from] io::Error),

    /// TLS 握手失败（证书被拒、协议不匹配、对端不是 TLS 等）。
    #[error("TLS 握手失败：{0}")]
    Handshake(String),

    /// pinning 明确拒绝：对端证书指纹与记录不一致。
    ///
    /// 单独成一个变体而不是并进 `Handshake`：这两种失败对用户的意义完全不同——
    /// 一种可能是网络或版本问题，另一种是"有人在中间"。
    #[error("对端证书指纹与记录不一致（服务端换了证书，或有人在中间冒充）")]
    FingerprintMismatch,

    /// 信任存储相关（指纹不一致 / 文件损坏）。
    #[error(transparent)]
    Trust(#[from] TrustError),

    /// 帧或消息层错误。
    #[error("协议错误：{0}")]
    Protocol(String),

    /// 心跳没等到 PONG。
    #[error("对端回了非预期消息（type {0}）")]
    UnexpectedReply(u8),
}

impl CtrlError {
    /// 前端使用的稳定错误码。
    pub fn code(&self) -> &'static str {
        match self {
            Self::Timeout(..) => "timeout",
            Self::Io(_) => "network",
            Self::Handshake(_) => "tls_handshake",
            Self::FingerprintMismatch => "tls_fingerprint_mismatch",
            Self::Trust(TrustError::Mismatch { .. }) => "tls_fingerprint_mismatch",
            Self::Trust(_) => "trust_storage",
            Self::Protocol(_) => "protocol",
            Self::UnexpectedReply(_) => "unexpected_reply",
        }
    }
}

/// 一次探测的结果。
#[derive(Debug, Clone)]
pub struct PingReport {
    /// PING 发出到 PONG 收到的往返毫秒数（不含握手的建连时间）。
    pub rtt_ms: u64,
    /// 对端证书指纹（64 位小写 hex）。
    pub fingerprint: String,
    /// 本次是否是首次见到该地址（即刚刚记录了信任）。
    pub first_seen: bool,
}

/// 连接 `addr`（`host:port`）并测一次心跳往返。
///
/// 信任存储里已有记录时用严格 pinning；没有记录时走 TOFU，握手后立刻记录。
pub async fn ping(addr: &str, store: &mut TrustStore) -> Result<PingReport, CtrlError> {
    let (mut stream, fingerprint, decision) = establish_tls(addr, store).await?;

    let ping = ControlMsg::Ping(Empty {});
    let body = ping
        .encode()
        .map_err(|err| CtrlError::Protocol(err.to_string()))?;

    let started = Instant::now();
    // 写也要设超时：对端不读时 send buffer 会满，write_all 会一直阻塞。
    // 只给读设超时的话，界面会永久停在"连接中"，而互斥锁还握在命令手里。
    timeout(
        PING_TIMEOUT,
        write_frame(
            &mut stream,
            Header::new(ping.ty(), body.len() as u32),
            &body,
        ),
    )
    .await
    .map_err(|_| CtrlError::Timeout("发送心跳", PING_TIMEOUT))??;

    let (header, payload) = timeout(PING_TIMEOUT, read_frame(&mut stream))
        .await
        .map_err(|_| CtrlError::Timeout("心跳应答", PING_TIMEOUT))??;
    let rtt_ms = started.elapsed().as_millis() as u64;

    match ControlMsg::decode(header.ty, &payload) {
        Ok(Some(ControlMsg::Pong(_))) => {}
        Ok(Some(_)) => return Err(CtrlError::UnexpectedReply(header.ty)),
        Ok(None) => return Err(CtrlError::UnexpectedReply(header.ty)),
        Err(err) => return Err(CtrlError::Protocol(err.to_string())),
    }

    // 探测完就关：一次性探测是 T0.8 的验收资产，与常驻会话（`ctrl_session`）并存。
    let _ = stream.shutdown().await;

    Ok(PingReport {
        rtt_ms,
        fingerprint,
        first_seen: matches!(decision, crate::trust::TrustDecision::FirstSeen),
    })
}

/// 已完成指纹校验、可直接收发帧的 TLS 流类型别名。
pub type TlsStream = tokio_rustls::client::TlsStream<TcpStream>;

/// 完成「TCP 建连 → TLS 握手（TOFU/pinning）→ 指纹比对」的完整建连，
/// 返回 TLS 流、对端指纹与本次信任判定。一次性探测（[`ping`]）与常驻会话共用
/// 这一条路径——信任判断必须只有一份实现，两条入口各写一遍必然漂移。
pub async fn establish_tls(
    addr: &str,
    store: &mut TrustStore,
) -> Result<(TlsStream, String, crate::trust::TrustDecision), CtrlError> {
    let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| CtrlError::Timeout("连接", CONNECT_TIMEOUT))??;

    // 心跳是小包。开着 Nagle 会把两次小写合并，测出来的 RTT 反映的是算法而不是链路。
    let _ = tcp.set_nodelay(true);

    let known = store.expected(addr).map(str::to_owned);
    let config = match known.as_deref() {
        Some(fingerprint) => build_client_config(fingerprint),
        None => build_client_config_tofu(),
    }
    .map_err(|err| CtrlError::Handshake(err.to_string()))?;

    let connector = TlsConnector::from(Arc::new(config));

    // 只做指纹 pinning，不看主机名；这个 SNI 值只是为了满足 rustls 的参数要求，
    // 换掉它不会放宽也不会收紧校验。
    let server_name =
        ServerName::try_from("peerline").map_err(|err| CtrlError::Handshake(err.to_string()))?;

    let stream = timeout(HANDSHAKE_TIMEOUT, connector.connect(server_name, tcp))
        .await
        .map_err(|_| CtrlError::Timeout("TLS 握手", HANDSHAKE_TIMEOUT))?
        .map_err(|err| classify_handshake_error(&err))?;

    let fingerprint = peer_fingerprint(stream.get_ref().1.peer_certificates())
        .ok_or_else(|| CtrlError::Handshake("对端没有提供证书".to_owned()))?;

    // 先认人，再说话。首次见到会在这里落盘；不一致会直接返回 Mismatch 并断开。
    let decision = store.decide(addr, &fingerprint)?;

    Ok((stream, fingerprint, decision))
}

/// 把握手错误分类。
///
/// `tokio-rustls` 会把手握错误包成 `io::Error`，要拆一层才能看到 rustls 的原始原因：
/// 只有"我们的 pinning 校验器拒绝了证书"这一种要单独报出来，其余仍算通用握手失败。
fn classify_handshake_error(err: &io::Error) -> CtrlError {
    if is_pinning_rejection(err) {
        return CtrlError::FingerprintMismatch;
    }
    CtrlError::Handshake(err.to_string())
}

fn is_pinning_rejection(err: &io::Error) -> bool {
    use rustls::{CertificateError, Error};

    matches!(
        err.get_ref()
            .and_then(|inner| inner.downcast_ref::<Error>()),
        Some(Error::InvalidCertificate(
            CertificateError::ApplicationVerificationFailure
        ))
    )
}
