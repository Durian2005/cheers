//! PeerLine 应用层协议。
//!
//! 本 crate 是 `docs/protocol.md` 的可执行版本：帧格式、消息类型都在这里落地，
//! 服务端与客户端共用同一份定义，避免两处各自声明枚举后悄悄漂移。
//!
//! 分三层：
//! - [`frame`]：传输层无关的定界逻辑，泛型 `AsyncRead`/`AsyncWrite`，因此明文、TLS、
//!   内存 duplex 都能用同一份代码（T0.5 接 TLS 时这里零改动）。
//! - [`msg`]：消息类型与序列化。
//! - [`identity`]：本机自签证书、私钥与指纹（两侧格式必须逐字节一致）。
//! - [`tls`]：客户端 TLS 配置，只以指纹为信任依据。

pub mod frame;
pub mod identity;
pub mod msg;
pub mod tls;

/// 帧协议版本。握手时校验，不匹配直接断开。
pub const PROTOCOL_VERSION: u8 = 1;

/// 单帧负载上限，8 MiB。超限视为恶意或错乱连接，直接断开而不是丢弃继续读。
pub const MAX_BODY: u32 = 8 * 1024 * 1024;
