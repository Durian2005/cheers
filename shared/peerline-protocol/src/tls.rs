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
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, Error, ServerConfig,
    SignatureScheme,
};

use crate::identity::certificate_fingerprint;
use crate::identity::Identity;

/// TLS 配置错误。
#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    /// 期望指纹格式不合法：必须是 64 位小写十六进制。
    #[error("指纹格式非法：{0}（期望 64 位小写 hex）")]
    InvalidFingerprint(String),

    /// 身份文件里的证书或私钥解析失败。
    #[error("身份解析失败：{0}")]
    Identity(String),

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

/// 构建 P2P **发起方**配置：既校验对端指纹，也出示自己的客户端证书。
///
/// 与 [`build_client_config`] 的唯一区别是最后一步用 `with_client_auth_cert` 而不是
/// `with_no_client_auth`。被动方**强制**要求客户端证书，不发的话握手直接在服务端被拒——
/// 现象是发起方只看到 `peer closed connection`，很容易被当成网络问题。
pub fn build_client_config_mtls(
    expected_fingerprint: &str,
    identity: &Identity,
) -> Result<ClientConfig, TlsError> {
    validate_fingerprint(expected_fingerprint)?;

    let (certs, key) = key_material(identity)?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());

    let config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedVerifier {
            expected: expected_fingerprint.to_owned(),
            provider,
        }))
        .with_client_auth_cert(certs, key)?;

    Ok(config)
}

/// 构建首次连接（TOFU）用的客户端配置：**接受未知证书，但签名照常校验**。
/// 与 [`build_client_config`] 的分工（调用方必须遵守，否则 TOFU 会退化成"随便谁都能连"）：
/// - 信任存储里**没有**该地址时，握手前无从得知指纹，只能用这个配置；
/// - 握手后立刻用 [`peer_fingerprint`] 取指纹落库；
/// - 一旦存储里**有**记录，必须换回 [`build_client_config`]——指纹不符会在握手阶段就失败，
///   不会走到应用层。
///
/// 这不是"降级明文"：TLS 照常、签名照常，只是把"对端是谁"的判断推迟到拿到证书之后。
pub fn build_client_config_tofu() -> Result<ClientConfig, TlsError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());

    let config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(TofuVerifier { provider }))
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

/// 判断握手错误是否来自「我们的 pinning 校验器拒绝了证书」。
///
/// `tokio-rustls` 会把 rustls 的错误包进 `io::Error`，要拆一层才看得到原始原因。
/// 控制通道（[`build_client_config`]）与 P2P 发起方（[`build_client_config_mtls`]）
/// 都要做同样的判断，所以只写一份——两处各写一遍，迟早有一处漏掉
/// `ApplicationVerificationFailure` 而把"有人在中间"报成"网络错误"。
pub fn is_pinning_rejection(err: &std::io::Error) -> bool {
    matches!(
        err.get_ref()
            .and_then(|inner| inner.downcast_ref::<Error>()),
        Some(Error::InvalidCertificate(
            CertificateError::ApplicationVerificationFailure
        ))
    )
}

/// 构建 P2P **被动方**（TLS 服务端角色）的配置：强制要求客户端证书，但不验证书链。
///
/// # 为什么"接受任意证书"不是漏洞
///
/// 自签证书没有 CA，验证书链只会得到"全部不通过"。这里的身份判断完全不依赖证书链，
/// 而是两步（协议 §7.2）：
///
/// 1. 握手拿到对端证书 DER 的 SHA-256——这一步只解决"这张证书长什么样"；
/// 2. 经控制通道 `PEER_IDENTIFY_REQ(50)` 反查这个指纹属于谁——这一步才解决"他是谁"。
///
/// 所以本配置**只负责要求对端出示证书**，归属判断在 `p2p::gate`，两者缺一不可：
/// 只放行不要求 → 对端不交证书，拿不到指纹；只要求不反查 → 谁都能自称好友。
///
/// 这与 ADR-012 的决定一致。**不要**把它改成白名单——那需要在每台机器维护一份
/// 与好友列表同步的信任清单，换证书就失效，正是这个方案被否决的原因。
///
/// # 为什么必须 [`ClientCertVerifier::client_auth_mandatory`]
///
/// 只"接受"不"要求"时，对端可以选择不发证书，握手照样成功，而服务端此刻
/// 手上没有任何可用于反查的东西——闸门退化成"谁都能进"。
pub fn build_server_config_mtls(identity: &Identity) -> Result<ServerConfig, TlsError> {
    let (certs, key) = key_material(identity)?;

    let provider = Arc::new(rustls::crypto::ring::default_provider());

    let config = ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(Arc::new(AcceptAnyClientCert { provider }))
        .with_single_cert(certs, key)?;

    Ok(config)
}

/// 把身份里的 PEM 解析成 rustls 需要的证书链与私钥。
fn key_material(
    identity: &Identity,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), TlsError> {
    let mut cert_reader = std::io::Cursor::new(identity.cert_pem().as_bytes());
    let cert = rustls_pemfile::certs(&mut cert_reader)
        .next()
        .transpose()
        .map_err(|err| TlsError::Identity(format!("cert.pem 无法解析：{err}")))?
        .ok_or_else(|| TlsError::Identity("cert.pem 里没有证书".to_owned()))?;

    let mut key_reader = std::io::Cursor::new(identity.key_pem().as_bytes());
    let key = rustls_pemfile::private_key(&mut key_reader)
        .map_err(|err| TlsError::Identity(format!("key.pem 无法解析：{err}")))?
        .ok_or_else(|| TlsError::Identity("key.pem 里没有私钥".to_owned()))?;

    Ok((vec![cert], key))
}

/// 要求客户端证书、但不验证书链的校验器。理由见 [`build_server_config_mtls`]。
#[derive(Debug)]
struct AcceptAnyClientCert {
    /// 签名算法集合。签名**必须**真校验：不验签的话，对端可以拿别人的证书
    /// 配上自己的私钥来握手，反查出来的归属就成了栽赃。
    provider: Arc<CryptoProvider>,
}

impl ClientCertVerifier for AcceptAnyClientCert {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        // 空列表 = "不限定签发者，有什么证书就发什么"。自签场景下这是唯一正确的取值：
        // 填了任何 DN 都会让客户端挑不出一张"符合要求"的证书，从而干脆不发。
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        // 故意放行：身份由「指纹 → 归属」决定，不由证书链决定（见类型注释）。
        // 放行的只是"这张证书的签发者是谁"，不是"这个人是谁"。
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        check_tls12_signature(&self.provider, message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        check_tls13_signature(&self.provider, message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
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
        check_tls12_signature(&self.provider, message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        check_tls13_signature(&self.provider, message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// 首次连接用的校验器：照单全收证书，但要求对端能正确签名。
///
/// 存在的理由只有一个——TOFU 在握手前不可能知道指纹。它把身份判断推迟到
/// 握手之后（`peer_fingerprint` + 落库），而不是省掉判断。
#[derive(Debug)]
struct TofuVerifier {
    /// 与 [`PinnedVerifier`] 共用同一套算法集合。
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for TofuVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        // 故意放行证书链：此时还不知道该信谁。调用方拿到连接后必须立刻
        // 用 peer_fingerprint 取值并写入信任存储；已有记录时不允许走到这里。
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        check_tls12_signature(&self.provider, message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        check_tls13_signature(&self.provider, message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

// 签名校验只有这一处实现，两个 verifier 都调它：
// 想"少写点"而在这里返回 Ok，等于让整条 TLS 只剩加密、没有身份。
fn check_tls12_signature(
    provider: &CryptoProvider,
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, Error> {
    rustls::crypto::verify_tls12_signature(
        message,
        cert,
        dss,
        &provider.signature_verification_algorithms,
    )
}

fn check_tls13_signature(
    provider: &CryptoProvider,
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, Error> {
    rustls::crypto::verify_tls13_signature(
        message,
        cert,
        dss,
        &provider.signature_verification_algorithms,
    )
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
