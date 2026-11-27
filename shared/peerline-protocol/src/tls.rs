//! 客户端 TLS：自签证书 + 指纹 pinning。
//!
//! 不建 CA、不做证书链校验，信任的唯一依据是**指纹**（DER 的 SHA-256、小写 hex）。
//! 首次连接时指纹来自 TOFU 记录或服务端信令（见 `docs/protocol.md` §7）。
//!
//! 安全边界（改这段之前先读 `docs/tasks/M0.md` T0.5）：
//! - 只覆写 `verify_server_cert` 做指纹比对；
//! - `verify_tls12_signature` / `verify_tls13_signature` **必须**转调 rustls 的实现。
//!   图省事写 `Ok(())` 等于接受任意签名：加密照常，但对方是谁完全不知道，比明文更危险
//!   —— 因为它看起来是安全的；
//! - 任何校验失败都直接断开，不存在降级明文的开关。

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, Error, SignatureScheme};

use crate::identity::certificate_fingerprint;

/// TLS 配置错误。
#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    /// 期望指纹格式不合法：必须是 64 位小写十六进制。
    #[error("指纹格式非法：{0}（期望 64 位小写 hex）")]
    InvalidFingerprint(String),

    /// rustls 拒绝构建配置（例如协议版本不受当前 crypto provider 支持）。
    #[error("TLS 配置构建失败：{0}")]
    Config(#[from] Error),
}

/// 构建只信任指定指纹的客户端配置。
///
/// 指纹非法时在**建连之前**就返回错误，避免带着一个永远匹配不上的期望值去握手，
/// 让现场把「配置写错」误判成「网络问题」。
pub fn build_client_config(expected_fingerprint: &str) -> Result<ClientConfig, TlsError> {
    validate_fingerprint(expected_fingerprint)?;

    // 显式指定 ring：本仓库关闭了 rustls 的默认特性，不依赖进程级的默认 provider。
    let provider = Arc::new(rustls::crypto::ring::default_provider());

    let config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedVerifier {
            expected: expected_fingerprint.to_owned(),
            provider,
        }))
        .with_no_client_auth();

    Ok(config)
}

/// 从对端证书链里取出叶子证书的指纹。
///
/// 空链返回 `None`：调用方应把它当作校验失败，而不是「没有指纹所以放行」。
pub fn peer_fingerprint(certs: Option<&[CertificateDer<'_>]>) -> Option<String> {
    let end_entity = certs?.first()?;
    Some(certificate_fingerprint(end_entity.as_ref()))
}

/// 只认指纹的服务端证书校验器。
#[derive(Debug)]
struct PinnedVerifier {
    /// 期望的指纹，构造时已校验格式。
    expected: String,
    /// 用于签名校验的算法集合。签名必须真校验，见模块注释。
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let actual = peer_fingerprint(Some(std::slice::from_ref(end_entity)))
            .ok_or(Error::InvalidCertificate(CertificateError::BadEncoding))?;

        if actual == self.expected {
            Ok(ServerCertVerified::assertion())
        } else {
            // 固定用 ApplicationVerificationFailure：调用方只需判断「不是我以为的那个人」，
            // 不需要区分是证书换了还是指纹抄错了。
            Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// 指纹格式：64 位、仅 0-9a-f。
///
/// 不接受大写：两侧约定的就是小写 hex，放宽只会让「格式不一致」的问题拖到联调才暴露。
fn validate_fingerprint(value: &str) -> Result<(), TlsError> {
    let valid = value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));

    if valid {
        Ok(())
    } else {
        Err(TlsError::InvalidFingerprint(value.to_owned()))
    }
}
