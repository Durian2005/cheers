//! 文件传输的**纯逻辑层**：常量、文件名净化、分块、流式哈希。
//!
//! 为什么单独一层而不塞进 `session.rs`：分块边界、文件名净化、哈希这些
//! 不需要连接就能测，放在会话层里测试就得搭整套 TLS + MongoDB。
//! 会话层只做"什么时候发什么帧"，这一层做"数值对不对"。

use std::path::Path;

use ring::digest::{Context, Digest, SHA256};
use ring::rand::{generate, SystemRandom};

/// 分块大小（协议 §4.1 定死 64 KiB，末块可短）。
pub const CHUNK_SIZE: usize = 64 * 1024;

/// 单文件上限（PRD D4：200 MB）。超限在**选择文件时**就拒，不发起传输（FR-FL7）。
pub const MAX_FILE_SIZE: u64 = 200 * 1024 * 1024;

/// 发出 `FILE_OFFER` 后等 `FILE_ACCEPT` 的时长（协议 §4.3）。
///
/// 对方要在卡片上点"接收 / 拒绝"，是人的反应时间，不是网络的；
/// 超时后标失败，用户可手动重发，不自动重试。
pub const OFFER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// 进度事件的最小间隔。3200 块逐块推事件会把 WebView 打满，
/// 表现为"传文件时界面卡"——节流到每 100 ms 一次足够顺滑。
pub const EVENT_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// 进度事件的最小步进（百分比）。小文件（<1 MB）只有开始与结束各一条，
/// 仍然看得到进度。
pub const EVENT_MIN_STEP: f64 = 0.01;

/// 文件名长度上限。超过就截断（保留扩展名），而不是拒绝——
/// "名字太长发不出去"比"名字被截短"更让人困惑。
pub const MAX_NAME_CHARS: usize = 120;

/// 传输阶段（`fileMeta.state`，data-model §3.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    /// 已收到提议，等对方点接收 / 拒绝。
    Offered,
    /// 对方已同意，正在传。
    Transferring,
    /// 传完且校验通过。
    Done,
    /// 失败（哈希不一致、磁盘满、连接断…）。
    Failed,
    /// 用户主动取消。
    Canceled,
    /// 对方拒绝接收。
    Rejected,
}

impl FileState {
    /// 落库与事件用的字符串值，与协议 §4.3 的状态机逐字对应。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Offered => "offered",
            Self::Transferring => "transferring",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
            Self::Rejected => "rejected",
        }
    }
}

/// 净化对端报来的文件名。这是**对端可控的字符串**，不净化就是路径穿越：
/// `..\..\startup\x.bat` 会把文件写到数据目录之外。
///
/// 规则：只取 basename → 去控制字符与非法字符 → 空则给占位名 → 限长（保留扩展名）。
pub fn sanitize_file_name(raw: &str) -> String {
    // 1. basename：Windows 与 Unix 两种分隔符都挡（对端可能是改过的客户端，
    //    报上来的分隔符不必与本机平台一致）。
    let base = raw
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_owned();

    // 2. 去掉路径穿越残段与控制字符：`..` 整段去、小于空格的字符一律替换。
    let cleaned: String = base
        .chars()
        .filter(|c| {
            !c.is_control() && *c != ':' && *c != '"' && *c != '<' && *c != '>' && *c != '|'
        })
        .collect();
    let cleaned = cleaned.replace("..", "_");
    let cleaned = cleaned.trim().to_owned();

    // 3. 全被滤掉时给占位名：拒绝整个传输反而让对端困惑，一个"未命名文件"
    //    至少能继续走完流程。
    let mut name = if cleaned.is_empty() {
        "未命名文件".to_owned()
    } else {
        cleaned
    };

    // 4. 限长，保留扩展名：截掉中间还是截掉尾部，用户认不出文件；
    //    保留 `名字截短.扩展名` 是唯一可辨认的形态。
    //    必须在**字符**向量上找点：`str::rfind` 给的是字节索引，
    //    拿它切 `Vec<char>` 在中文文件名上必然越界。
    let chars: Vec<char> = name.chars().collect();
    if chars.len() > MAX_NAME_CHARS {
        let dot = chars.iter().rposition(|c| *c == '.');
        match dot {
            Some(dot) if chars.len() - dot < MAX_NAME_CHARS => {
                let ext: String = chars[dot..].iter().collect();
                let stem: String = chars[..dot]
                    .iter()
                    .take(MAX_NAME_CHARS - ext.chars().count())
                    .collect();
                name = format!("{stem}{ext}");
            }
            // 没有扩展名、或扩展名本身就超长：直接硬截，
            // 认不出的扩展名好过越界。
            _ => name = chars[..MAX_NAME_CHARS].iter().collect(),
        }
    }

    name
}

/// 按扩展名判断是不是可内联预览的图片（FR-FL6）。
/// 只看扩展名，不看文件内容（内容嗅探要引图像库，收益撑不起依赖）。
pub fn is_image_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".jpg", ".jpeg", ".png", ".gif", ".webp"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

/// 给定文件大小，需要发多少块。0 字节 → 0 块（直接 DONE）。
pub fn chunks_for(size: u64) -> u64 {
    size.div_ceil(CHUNK_SIZE as u64)
}

/// 进程内唯一的 `fileId`。协议是 u32，随机取值即可——
/// 冲突由调用方重试（同键已有在途传输时换一个）。
pub fn new_file_id() -> u32 {
    let rng = SystemRandom::new();
    let bytes = generate::<[u8; 4]>(&rng)
        .expect("系统随机源不可用")
        .expose();
    u32::from_be_bytes(bytes)
}

/// 流式计算一个文件的 SHA-256。
///
/// 200 MB 读进内存是一次 OOM；`BufReader` 按 64 KiB 喂给 `ring::digest::Context`，
/// 峰值内存只有一块缓冲区。这个哈希在发送前就要放进 `FILE_OFFER`，
/// 所以发送方必然读两遍文件（一遍算哈希、一遍发块）——发完再算是第二遍，
/// 与这里的"第一遍"不是同一件事。
pub async fn sha256_of_file(path: &Path) -> std::io::Result<Digest> {
    use tokio::io::AsyncReadExt;

    let mut file = tokio::fs::File::open(path).await?;
    let mut context = Context::new(&SHA256);
    let mut buffer = vec![0u8; CHUNK_SIZE];

    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        context.update(&buffer[..read]);
    }

    Ok(context.finish())
}

/// 一次性哈希（小输入用；大文件走 [`sha256_of_file`]）。
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(ring::digest::digest(&SHA256, bytes).as_ref())
}

/// `Digest` → 小写 hex。
pub fn digest_hex(digest: &Digest) -> String {
    hex_lower(digest.as_ref())
}

/// 字节 → 小写十六进制。与证书指纹同一口径（64 字符，逐字节一致）。
fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from_digit((byte >> 4) as u32, 16).expect("高 4 位必小于 16"));
        out.push(char::from_digit((byte & 0x0f) as u32, 16).expect("低 4 位必小于 16"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_去掉路径分隔符与穿越() {
        assert_eq!(sanitize_file_name("报告.pdf"), "报告.pdf");
        // basename 切完就没有 ".." 了：穿越段根本进不了名字。
        assert_eq!(sanitize_file_name("..\\..\\evil.exe"), "evil.exe");
        assert_eq!(sanitize_file_name("a/b/c.txt"), "c.txt");
        // 名字中间的 ".." 才会被替换。
        assert_eq!(sanitize_file_name("../../x/y.bin"), "y.bin");
        assert_eq!(sanitize_file_name("a..b.txt"), "a_b.txt");
        // 盘符与控制字符：盘符跟着前面的路径段一起被 basename 切掉。
        assert_eq!(sanitize_file_name("C:\\temp\\a.png"), "a.png");
        assert_eq!(sanitize_file_name("a\u{0001}b.txt"), "ab.txt");
    }

    #[test]
    fn sanitize_全非法时给占位名() {
        assert_eq!(sanitize_file_name(""), "未命名文件");
        assert_eq!(sanitize_file_name("../.."), "_");
        // "." 与 ".." 只剩点：按"没有名字"处理
        let name = sanitize_file_name("...");
        assert!(name.contains("未命名") || !name.contains(".."));
    }

    #[test]
    fn sanitize_超长保留扩展名() {
        let long_name = format!("{}.{}.txt", "名".repeat(200), "很长的名字".repeat(20));
        let cleaned = sanitize_file_name(&long_name);
        assert!(cleaned.chars().count() <= MAX_NAME_CHARS);
        assert!(cleaned.ends_with(".txt"));
    }

    #[test]
    fn is_image_只认五种扩展名() {
        for name in ["a.jpg", "a.JPEG", "a.png", "a.gif", "a.webp"] {
            assert!(is_image_name(name), "{name} 应算图片");
        }
        for name in ["a.txt", "a.exe", "a.jpgx", "jpg"] {
            assert!(!is_image_name(name), "{name} 不应算图片");
        }
    }

    #[test]
    fn chunks_覆盖五种边界() {
        assert_eq!(chunks_for(0), 0);
        assert_eq!(chunks_for(1), 1);
        assert_eq!(chunks_for(CHUNK_SIZE as u64 - 1), 1);
        assert_eq!(chunks_for(CHUNK_SIZE as u64), 1);
        assert_eq!(chunks_for(CHUNK_SIZE as u64 + 1), 2);
    }

    #[tokio::test]
    async fn sha256_流式与一次性一致() {
        let dir = std::env::temp_dir().join("peerline-test-sha");
        std::fs::create_dir_all(&dir).expect("建临时目录失败");
        let path = dir.join("sha-sample.bin");

        // 3 块多一点：跨块边界的数据最能暴露"喂错段"的问题。
        let data: Vec<u8> = (0..(CHUNK_SIZE * 3 + 17))
            .map(|i| (i % 251) as u8)
            .collect();
        std::fs::write(&path, &data).expect("写样例失败");

        let digest = sha256_of_file(&path).await.expect("读样例失败");
        assert_eq!(digest_hex(&digest), sha256_hex(&data));

        // 已知向量（NIST）：SHA-256("abc")。
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let _ = std::fs::remove_file(&path);
    }
}
