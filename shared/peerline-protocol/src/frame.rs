//! 帧编解码：TCP 字节流的定界。
//!
//! 设计要点（见 `docs/protocol.md` §2）：
//! - 8 字节定长头，全大端序；
//! - 签名保持泛型 `AsyncRead`/`AsyncWrite`，因此同一份代码能跑在明文、TLS、
//!   内存 duplex 上 —— T0.5 接 TLS 时这里零改动；
//! - 读用两次 `read_exact`：先读满头、再读满负载。**不能用** `read()` 读多少算多少，
//!   那是半包 bug 的源头。

use std::io;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{MAX_BODY, PROTOCOL_VERSION};

/// 帧头（8 字节，大端）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// 负载字节数，不含头本身。
    pub body_len: u32,
    /// 协议版本，握手时校验。
    pub ver: u8,
    /// 消息类型，见 `msg` 模块。
    pub ty: u8,
    /// 预留位，当前恒为 0。
    pub flags: u16,
}

impl Header {
    /// 帧头固定长度。
    pub const LEN: usize = 8;

    /// 构造一个当前版本、无标志位的帧头。
    pub fn new(ty: u8, body_len: u32) -> Self {
        Self {
            body_len,
            ver: PROTOCOL_VERSION,
            ty,
            flags: 0,
        }
    }

    /// 序列化为 8 字节。
    pub fn encode(&self) -> [u8; Self::LEN] {
        let mut buf = [0u8; Self::LEN];
        buf[0..4].copy_from_slice(&self.body_len.to_be_bytes());
        buf[4] = self.ver;
        buf[5] = self.ty;
        buf[6..8].copy_from_slice(&self.flags.to_be_bytes());
        buf
    }

    /// 从 8 字节反序列化，并校验版本与长度上限。
    ///
    /// 校验放在这里而不是调用方：任何一个读取方漏检都会变成内存耗尽的入口。
    pub fn decode(buf: &[u8; Self::LEN]) -> io::Result<Self> {
        let header = Self {
            body_len: u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]),
            ver: buf[4],
            ty: buf[5],
            flags: u16::from_be_bytes([buf[6], buf[7]]),
        };
        header.validate()?;
        Ok(header)
    }

    /// 版本与长度校验。单独暴露，便于调用方在自造帧头时也能复用。
    pub fn validate(&self) -> io::Result<()> {
        if self.ver != PROTOCOL_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("协议版本不匹配: 期望 {PROTOCOL_VERSION}, 实际 {}", self.ver),
            ));
        }
        if self.body_len > MAX_BODY {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("帧负载超限: {} > {MAX_BODY}", self.body_len),
            ));
        }
        Ok(())
    }
}

/// 读一个完整帧。
///
/// 返回 `(header, body)`。半包由 `read_exact` 内部等待处理；粘包由调用方循环调用本函数处理。
pub async fn read_frame<R>(reader: &mut R) -> io::Result<(Header, Vec<u8>)>
where
    R: AsyncRead + Unpin,
{
    let mut head = [0u8; Header::LEN];
    reader.read_exact(&mut head).await?;

    // decode 内部已做版本与长度校验：非法帧在分配内存之前就被拒掉。
    let header = Header::decode(&head)?;

    let mut body = vec![0u8; header.body_len as usize];
    if !body.is_empty() {
        reader.read_exact(&mut body).await?;
    }
    Ok((header, body))
}

/// 写一个完整帧。
///
/// 头与负载拼进同一缓冲区后一次 `write_all`：避免头、体分两次发包导致对端先读到半个头，
/// 也减少系统调用次数。
pub async fn write_frame<W>(writer: &mut W, header: Header, body: &[u8]) -> io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    if header.body_len as usize != body.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "帧头声明的长度 {} 与实际负载长度 {} 不一致",
                header.body_len,
                body.len()
            ),
        ));
    }
    header.validate()?;

    let mut buf = Vec::with_capacity(Header::LEN + body.len());
    buf.extend_from_slice(&header.encode());
    buf.extend_from_slice(body);
    writer.write_all(&buf).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 把头与负载拼成原始字节，用于精确控制"怎么切开发送"。
    fn raw(header: Header, body: &[u8]) -> Vec<u8> {
        let mut v = header.encode().to_vec();
        v.extend_from_slice(body);
        v
    }

    /// 粘包：两帧背靠背写入，连续读两次都要正确。
    #[tokio::test]
    async fn sticky_two_frames() {
        let (mut tx, mut rx) = tokio::io::duplex(1024);
        let h1 = Header::new(18, 2);
        let h2 = Header::new(21, 3);

        write_frame(&mut tx, h1, b"{}").await.unwrap();
        write_frame(&mut tx, h2, b"abc").await.unwrap();

        let (r1, b1) = read_frame(&mut rx).await.unwrap();
        let (r2, b2) = read_frame(&mut rx).await.unwrap();

        assert_eq!((r1, b1.as_slice()), (h1, b"{}".as_slice()));
        assert_eq!((r2, b2.as_slice()), (h2, b"abc".as_slice()));
    }

    /// 半包：把一帧拆成三段发送，且管道容量只有 8 字节，强制读方多次才拿全。
    #[tokio::test]
    async fn split_frame_across_writes() {
        let (mut tx, mut rx) = tokio::io::duplex(8);
        let body = vec![7u8; 100];
        let header = Header::new(21, body.len() as u32);
        let bytes = raw(header, &body);

        let writer = tokio::spawn(async move {
            for part in bytes.chunks(7) {
                tx.write_all(part).await.unwrap();
            }
        });

        let (h, b) = read_frame(&mut rx).await.unwrap();
        writer.await.unwrap();

        assert_eq!(h, header);
        assert_eq!(b, body);
    }

    /// 超长帧：在分配内存之前就拒绝。
    #[tokio::test]
    async fn oversized_body_rejected() {
        let (mut tx, mut rx) = tokio::io::duplex(64);
        let h = Header::new(21, MAX_BODY + 1);
        tx.write_all(&h.encode()).await.unwrap();

        let err = read_frame(&mut rx).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    /// 空负载：允许，读出来是空 Vec。
    #[tokio::test]
    async fn empty_body_ok() {
        let (mut tx, mut rx) = tokio::io::duplex(64);
        let h = Header::new(18, 0);
        write_frame(&mut tx, h, b"").await.unwrap();

        let (h2, b2) = read_frame(&mut rx).await.unwrap();
        assert_eq!(h2, h);
        assert!(b2.is_empty());
    }

    /// 错版本：拒绝，而不是当作未知字段忽略。
    #[tokio::test]
    async fn wrong_version_rejected() {
        let (mut tx, mut rx) = tokio::io::duplex(64);
        let mut bytes = Header::new(18, 2).encode();
        bytes[4] = 2; // ver 改成 2
        tx.write_all(&bytes).await.unwrap();

        let err = read_frame(&mut rx).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    /// 写帧时头里的长度与实际负载不一致，属于调用方 bug，必须报错而不是照发。
    #[tokio::test]
    async fn write_rejects_length_mismatch() {
        let (mut tx, _rx) = tokio::io::duplex(64);
        let err = write_frame(&mut tx, Header::new(21, 10), b"abc")
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
