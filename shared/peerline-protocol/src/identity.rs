//! 本机身份：自签证书与私钥的生成、加载、指纹计算。
//!
//! 两端各自生成自己的证书，服务端只在信令里转发**指纹**，私钥永远不出本机
//! （见 `docs/protocol.md` §7 与 ADR-008）。
//!
//! 约定（两侧必须逐字节一致）：
//! - 证书与私钥都以 PEM 落盘：`cert.pem` / `key.pem`（PKCS#8）；
//! - 指纹 = DER 编码的 SHA-256，小写十六进制、无分隔符、64 字符。

use std::fs;
use std::io::BufReader;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};

use rcgen::{CertificateParams, DnType, KeyPair, SanType, PKCS_ECDSA_P256_SHA256};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};

/// 证书文件名。
pub const CERT_FILE: &str = "cert.pem";

/// 私钥文件名（PKCS#8，未加密 —— 加密口令没有安全的存放处，反而会变成假安全）。
pub const KEY_FILE: &str = "key.pem";

/// 指纹的固定长度（SHA-256 的 32 字节转 hex）。
pub const FINGERPRINT_LEN: usize = 64;

/// 身份相关错误。
///
/// 加载失败时**不静默重建**：悄悄换一张证书会让所有已信任本机的对端校验失败，
/// 而且现场看起来像「网络问题」。宁可报错并要求人工删目录重置。
#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    /// 目录创建、文件读写失败。
    #[error("身份目录读写失败：{0}")]
    Io(#[from] std::io::Error),

    /// 证书生成失败。
    #[error("证书生成失败：{0}")]
    Generate(#[from] rcgen::Error),

    /// PEM 内容无法解析。
    #[error("身份文件损坏：{0}")]
    Corrupt(String),

    /// `cert.pem` 里找不到证书。
    #[error("cert.pem 里没有证书")]
    MissingCertificate,

    /// `key.pem` 里找不到私钥。
    #[error("key.pem 里没有私钥")]
    MissingPrivateKey,

    /// 两个文件只剩一个，属于上次写入中断。
    #[error("身份文件不完整：{0} 与 {1} 必须同时存在。删除 {2} 可重置身份")]
    Incomplete(String, String, String),
}

/// 本机身份：证书、私钥与指纹。
pub struct Identity {
    cert_pem: String,
    key_pem: String,
    fingerprint: String,
}

impl std::fmt::Debug for Identity {
    /// 手写 `Debug` 而不是 derive：私钥一旦被打进日志或 `dbg!` 输出，就等于泄漏。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("fingerprint", &self.fingerprint)
            .field("cert_pem", &"<PEM>")
            .field("key_pem", &"<已隐藏>")
            .finish()
    }
}

impl Identity {
    /// 从目录加载身份；目录里没有身份时生成一份。
    ///
    /// 幂等：文件存在就只读不写，重复调用不会换证书。
    pub fn load_or_create(directory: impl AsRef<Path>) -> Result<Self, IdentityError> {
        let directory = directory.as_ref();
        let cert_path = directory.join(CERT_FILE);
        let key_path = directory.join(KEY_FILE);

        match (cert_path.exists(), key_path.exists()) {
            (true, true) => Self::load(&cert_path, &key_path),
            (false, false) => Self::create(directory, &cert_path, &key_path),
            _ => Err(IdentityError::Incomplete(
                cert_path.display().to_string(),
                key_path.display().to_string(),
                directory.display().to_string(),
            )),
        }
    }

    /// 客户端默认身份目录：`%LOCALAPPDATA%\PeerLineData\certs`。
    ///
    /// 不能放安装目录 —— 卸载器会清空那一层，用户的身份与本地历史就一起没了。
    pub fn default_client_dir() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("PeerLineData").join("certs")
    }

    /// 证书的 SHA-256 指纹（小写 hex，64 字符）。
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// 证书 PEM 原文。
    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    /// 私钥 PEM 原文（PKCS#8）。不要写日志、不要发给对端。
    pub fn key_pem(&self) -> &str {
        &self.key_pem
    }

    fn load(cert_path: &Path, key_path: &Path) -> Result<Self, IdentityError> {
        let cert_pem = fs::read_to_string(cert_path)?;
        let key_pem = fs::read_to_string(key_path)?;

        let cert_der = first_certificate_der(&cert_pem)?;
        // 私钥也要解析一次：只校验证书，会把「私钥损坏」推迟到 TLS 握手时才炸。
        first_private_key(&key_pem)?;

        Ok(Self {
            fingerprint: certificate_fingerprint(&cert_der),
            cert_pem,
            key_pem,
        })
    }

    fn create(directory: &Path, cert_path: &Path, key_path: &Path) -> Result<Self, IdentityError> {
        fs::create_dir_all(directory)?;

        let key_pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;

        let mut params = CertificateParams::new(vec!["localhost".to_string()])?;
        params
            .distinguished_name
            .push(DnType::CommonName, "PeerLine");
        params
            .subject_alt_names
            .push(SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)));

        // 补一个本机出口 IPv4：局域网演示时对端用 IP 连过来，证书里没有这个 IP 就校验不过。
        if let Some(ip) = primary_ipv4() {
            if ip != Ipv4Addr::LOCALHOST {
                params
                    .subject_alt_names
                    .push(SanType::IpAddress(IpAddr::V4(ip)));
            }
        }

        // 有效期 10 年，提前一天生效以容忍两机时钟的小幅偏差。
        let now = OffsetDateTime::now_utc();
        params.not_before = now - Duration::days(1);
        params.not_after = now + Duration::days(365 * 10);

        let certificate = params.self_signed(&key_pair)?;
        let cert_pem = certificate.pem();
        let key_pem = key_pair.serialize_pem();

        // 先写私钥再写证书：中途失败会留下「只有私钥」的不完整状态，
        // 下次启动会明确报错，而不是悄悄重建一对新的。
        fs::write(key_path, &key_pem)?;
        fs::write(cert_path, &cert_pem)?;

        Ok(Self {
            fingerprint: certificate_fingerprint(certificate.der().as_ref()),
            cert_pem,
            key_pem,
        })
    }
}

/// 计算证书指纹：DER 的 SHA-256，小写 hex。
///
/// C# 侧必须得到完全相同的字符串：
/// `cert.GetCertHashString(HashAlgorithmName.SHA256).ToLowerInvariant()`。
pub fn certificate_fingerprint(cert_der: &[u8]) -> String {
    hex::encode(Sha256::digest(cert_der))
}

fn first_certificate_der(cert_pem: &str) -> Result<Vec<u8>, IdentityError> {
    let mut reader = BufReader::new(cert_pem.as_bytes());
    let der = rustls_pemfile::certs(&mut reader)
        .next()
        .transpose()
        .map_err(|e| IdentityError::Corrupt(format!("cert.pem 无法解析：{e}")))?
        .ok_or(IdentityError::MissingCertificate)?;
    Ok(der.to_vec())
}

fn first_private_key(key_pem: &str) -> Result<(), IdentityError> {
    let mut reader = BufReader::new(key_pem.as_bytes());
    rustls_pemfile::private_key(&mut reader)
        .map_err(|e| IdentityError::Corrupt(format!("key.pem 无法解析：{e}")))?
        .ok_or(IdentityError::MissingPrivateKey)?;
    Ok(())
}

/// 尽力取本机首个非回环 IPv4。
///
/// 用 UDP `connect`：不会真的发包，只让内核按路由表选一个出口地址。取不到就返回 `None`
/// （例如机器完全离线），证书里只保留 localhost 与 127.0.0.1。
fn primary_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(8, 8, 8, 8), 80)).ok()?;

    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_lowercase_hex_sha256() {
        // 空输入的 SHA-256 是固定值，用它确认算法与编码没写错。
        assert_eq!(
            certificate_fingerprint(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(certificate_fingerprint(b"").len(), FINGERPRINT_LEN);
    }
}
