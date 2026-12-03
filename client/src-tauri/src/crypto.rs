//! 闪照加密（protocol §8.1）：AES-256-GCM，分块 nonce = `iv`(8) ‖ `seq`(4, 大端)。
//!
//! 三条边界，写在最前面，避免后来者按"端到端加密"去理解它：
//!
//! 1. **这不是防服务端的加密**。密钥与密文存在同一台机器上（`enc.key` 就在本地库里），
//!    有本机权限的人解不出只是时间问题（ADR-010 已登记取舍）。它的目的是
//!    "库里、磁盘上搜不到明文"，以及"密文被顺手改一位能被发现"（GCM tag）。
//! 2. **nonce 绝不允许重用**。AES-GCM 一旦重用 (key, nonce)，明文异或会直接泄露，
//!    伪造的 tag 也能通过。所以：每条消息一把新 key；`seq` 单调递增且由发送循环保证；
//!    [`SealSession`] 在序号不连续时**直接报错**，而不是"凑合加密"。
//! 3. **失败必须是显式错误**。解不开就是解不开（对端改过、密文损坏、key 不匹配），
//!    上层要回 `FILE_ERROR{decrypt_failed}` 并让界面显示"闪照已损坏"，不许退化成明文。

use base64::Engine as _;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};

/// 密钥长度（AES-256）。
pub const KEY_LEN: usize = 32;
/// 每条消息的随机前缀长度（nonce 的前 8 字节）。
pub const IV_LEN: usize = 8;
/// GCM 认证标签长度。密文末尾固定附 16 字节。
pub const TAG_LEN: usize = 16;

/// 加密层错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CryptoError {
    /// 密钥 / iv 长度不对（多半是协议字段被写坏）。
    #[error("闪照密钥或 iv 长度不合法")]
    BadParams,

    /// 序号与期望不符：再加密就会造成 nonce 重用，必须拒绝。
    #[error("闪照块序号不连续（期望 {expected}，收到 {actual}）")]
    NonceReuse {
        /// 期望的序号。
        expected: u32,
        /// 实际传入的序号。
        actual: u32,
    },

    /// 解密或标签校验失败。
    #[error("闪照解密失败")]
    Decrypt,

    /// Base64 解码失败。
    #[error("闪照字段编码不合法")]
    BadEncoding,
}

/// 生成一把新密钥。每条闪照消息一把，用完即弃。
pub fn generate_key() -> [u8; KEY_LEN] {
    let mut key = [0u8; KEY_LEN];
    // `SystemRandom` 拿不到熵时 panic 是合理的：此时继续跑就等于用弱密钥加密。
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut key)
        .expect("系统随机数不可用");
    key
}

/// 生成 nonce 的随机前缀。
pub fn generate_iv() -> [u8; IV_LEN] {
    let mut iv = [0u8; IV_LEN];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut iv)
        .expect("系统随机数不可用");
    iv
}

/// Base64 编码（标准字母表，与协议字段同一口径）。
pub fn to_base64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Base64 解码。
pub fn from_base64(value: &str) -> Result<Vec<u8>, CryptoError> {
    base64::engine::general_purpose::STANDARD
        .decode(value)
        .map_err(|_| CryptoError::BadEncoding)
}

/// 拼出某一块的 12 字节 nonce：`iv`(8) ‖ `seq`(4, 大端)。
///
/// 块序号就是 `FILE_CHUNK.seq`，天然唯一——这是不用"每块随机 nonce 随块下发"的原因：
/// 那会多 12 字节块头，还要额外校验，收益为零。
pub fn chunk_nonce(iv: &[u8], seq: u32) -> Result<[u8; 12], CryptoError> {
    if iv.len() != IV_LEN {
        return Err(CryptoError::BadParams);
    }
    let mut nonce = [0u8; 12];
    nonce[..IV_LEN].copy_from_slice(iv);
    nonce[IV_LEN..].copy_from_slice(&seq.to_be_bytes());
    Ok(nonce)
}

/// 一次性解密的密钥封装（无序号状态）。
///
/// 用于**解密**：接收方按帧里的 `seq` 逐块解，顺序由 `RecvContext.expected_seq` 保证。
fn open_key(key: &[u8]) -> Result<LessSafeKey, CryptoError> {
    if key.len() != KEY_LEN {
        return Err(CryptoError::BadParams);
    }
    UnboundKey::new(&AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| CryptoError::BadParams)
}

/// 解一块密文。失败一律 [`CryptoError::Decrypt`]——tag 不对、密文截断、key 不匹配
/// 在密码学上是同一件事，对上层没有必要区分。
pub fn open_chunk(key: &[u8], iv: &[u8], seq: u32, cipher: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let key = open_key(key)?;
    let nonce = chunk_nonce(iv, seq)?;
    let mut buffer = cipher.to_vec();
    let plain = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::empty(),
            &mut buffer,
        )
        .map_err(|_| CryptoError::Decrypt)?;
    Ok(plain.to_vec())
}

/// 发送侧的加密会话：**有序号状态**，用来在真正加密前拦住 nonce 重用。
///
/// 单块文字闪照用 [`Self::seal_first`]（seq 必须为 0）；图片闪照按块调用 [`Self::seal`]。
/// 序号必须从 0 开始连续递增——调用方跳号说明分块逻辑坏了，此时继续加密就是安全问题。
pub struct SealSession {
    key: LessSafeKey,
    iv: [u8; IV_LEN],
    next_seq: u32,
}

impl SealSession {
    /// 用给定 key / iv 建会话。
    pub fn new(key: &[u8], iv: &[u8]) -> Result<Self, CryptoError> {
        if iv.len() != IV_LEN {
            return Err(CryptoError::BadParams);
        }
        let mut fixed = [0u8; IV_LEN];
        fixed.copy_from_slice(iv);
        Ok(Self {
            key: open_key(key)?,
            iv: fixed,
            next_seq: 0,
        })
    }

    /// 加密第 `seq` 块。序号不连续直接报错（nonce 重用是硬安全边界）。
    pub fn seal(&mut self, seq: u32, plain: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if seq != self.next_seq {
            return Err(CryptoError::NonceReuse {
                expected: self.next_seq,
                actual: seq,
            });
        }

        let nonce = chunk_nonce(&self.iv, seq)?;
        let mut buffer = Vec::with_capacity(plain.len() + TAG_LEN);
        buffer.extend_from_slice(plain);
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::empty(),
                &mut buffer,
            )
            .map_err(|_| CryptoError::Decrypt)?;

        self.next_seq += 1;
        Ok(buffer)
    }

    /// 加密唯一一块（文字闪照）。等价于 `seal(0, plain)`。
    pub fn seal_first(&mut self, plain: &[u8]) -> Result<Vec<u8>, CryptoError> {
        self.seal(0, plain)
    }
}

/// 文字闪照的揭开时长：`clamp(3 + ceil((字数-1)/8), 3, 15)`（protocol §8.2）。
///
/// 由**发送方**算好下发，接收方只读不重算：两端各算一遍就会出现
/// "倒计时不一样"这种没法归因的差异。
///
/// `-1` 不是笔误：1 个字的闪照也该是 3 秒，而不是 4 秒。用 `ceil(字数/8)`
/// 时 `n=1` 会得到 1，直接把最短时长顶到 4 秒——文档原式与验收表（1→3、8→4）矛盾，
/// 2026-12-03 按验收表订正为 `(n-1)`，见 `docs/protocol.md` §8.2。
pub fn reveal_sec_for(chars: usize) -> u8 {
    let raw = 3 + (chars.saturating_sub(1)).div_ceil(8);
    raw.clamp(3, 15) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reveal_sec_matches_protocol_table() {
        // 与任务卡 T4.7 的验收表逐项对齐。
        for (chars, expected) in [(1, 3), (8, 4), (20, 6), (50, 10), (96, 15), (4000, 15)] {
            assert_eq!(reveal_sec_for(chars), expected, "{chars} 字符");
        }
    }

    #[test]
    fn roundtrip_single_chunk() {
        let key = generate_key();
        let iv = generate_iv();
        let mut seal = SealSession::new(&key, &iv).expect("建会话");

        let plain = "这条消息只该被看见一次".as_bytes();
        let cipher = seal.seal_first(plain).expect("加密");

        // 密文必须比明文长一个 tag，且不与明文相同。
        assert_eq!(cipher.len(), plain.len() + TAG_LEN);
        assert_ne!(&cipher[..plain.len()], plain);

        let opened = open_chunk(&key, &iv, 0, &cipher).expect("解密");
        assert_eq!(opened, plain);
    }

    #[test]
    fn same_plaintext_encrypts_differently() {
        // 每次 iv 随机：同一条明文两次加密的结果必须不同（否则密文可被比对）。
        let plain = b"hello";
        let first = {
            let key = generate_key();
            let iv = generate_iv();
            let mut seal = SealSession::new(&key, &iv).expect("建会话");
            seal.seal_first(plain).expect("加密")
        };
        let second = {
            let key = generate_key();
            let iv = generate_iv();
            let mut seal = SealSession::new(&key, &iv).expect("建会话");
            seal.seal_first(plain).expect("加密")
        };
        assert_ne!(first, second);
    }

    #[test]
    fn seq_must_be_contiguous() {
        let key = generate_key();
        let iv = generate_iv();
        let mut seal = SealSession::new(&key, &iv).expect("建会话");

        seal.seal(0, b"a").expect("第 0 块");
        // 跳号：再加密就会让 (key, nonce) 落到一块从未用过的序号上没问题，
        // 但"漏掉一块"意味着分块逻辑错了 —— 这里必须报错而不是静默继续。
        let err = seal.seal(2, b"c").expect_err("跳号必须被拒");
        assert_eq!(
            err,
            CryptoError::NonceReuse {
                expected: 1,
                actual: 2
            }
        );
        // 重放同一序号同样被拒（这才是真正的 nonce 重用）。
        let err = seal.seal(0, b"a").expect_err("重放必须被拒");
        assert!(matches!(err, CryptoError::NonceReuse { .. }));
    }

    #[test]
    fn tampered_ciphertext_is_rejected() {
        let key = generate_key();
        let iv = generate_iv();
        let mut seal = SealSession::new(&key, &iv).expect("建会话");
        let mut cipher = seal.seal_first(b"secret").expect("加密");

        // 改一位：GCM tag 必须发现。
        cipher[0] ^= 0xFF;
        assert_eq!(open_chunk(&key, &iv, 0, &cipher), Err(CryptoError::Decrypt));
    }

    #[test]
    fn wrong_seq_cannot_open() {
        // 用别的 seq 解同一块密文 → nonce 不同 → 认证失败。
        let key = generate_key();
        let iv = generate_iv();
        let mut seal = SealSession::new(&key, &iv).expect("建会话");
        let cipher = seal.seal_first(b"secret").expect("加密");
        assert_eq!(open_chunk(&key, &iv, 1, &cipher), Err(CryptoError::Decrypt));
    }

    #[test]
    fn bad_key_or_iv_length_is_rejected() {
        assert_eq!(
            open_chunk(&[0u8; 3], &[0u8; 8], 0, b"x"),
            Err(CryptoError::BadParams)
        );
        assert_eq!(
            open_chunk(&[0u8; 32], &[0u8; 4], 0, b"x"),
            Err(CryptoError::BadParams)
        );
        assert!(SealSession::new(&[0u8; 16], &[0u8; 8]).is_err());
    }
}
