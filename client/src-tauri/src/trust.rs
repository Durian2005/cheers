//! 信任存储：TOFU（Trust On First Use，首次使用即信任）。
//!
//! 只存「地址 → 指纹」，不存证书本身：证书可以重签，而指纹是判断
//! 「对端还是不是原来那个」的唯一依据。
//!
//! 落盘用「临时文件 + 重命名」而不是直接覆写：进程在写一半时被杀，
//! 旧记录仍然完整。半个 JSON 比没有记录更糟——它会让人误以为"重连一次就好"，
//! 而实际上信任根已经丢了。

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 信任存储文件名。
pub const TRUST_FILE_NAME: &str = "known_hosts.json";

/// 存储格式版本。以后若改结构，靠它做迁移，而不是靠猜。
const FORMAT_VERSION: u8 = 1;

/// 一次比对的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustDecision {
    /// 这个地址第一次见，指纹已记录。
    FirstSeen,
    /// 与记录一致。
    Known,
}

/// 信任存储错误。
#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    /// 记录与实际不一致：**可能被冒充**，也可能是服务端换了证书。两种都必须断开。
    #[error("服务端身份已变化：记录 {expected}，实际 {actual}")]
    Mismatch { expected: String, actual: String },

    /// 文件读写失败。
    #[error("信任存储读写失败：{0}")]
    Io(#[from] io::Error),

    /// 文件存在但解析不了。**不要**自动清空重来：那等于把攻击痕迹抹掉。
    #[error("信任存储格式损坏（{path}）：{detail}")]
    Corrupt { path: PathBuf, detail: String },
}

#[derive(Debug, Serialize, Deserialize)]
struct FileFormat {
    version: u8,
    hosts: BTreeMap<String, Entry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    fingerprint: String,
    /// 首次记录时间（Unix 秒，UTC）。只为排查方便，不参与判断。
    /// 用整数而不是格式化的时间串：免掉 `time` 的 formatting 特性依赖。
    first_seen: i64,
}

/// 内存中的信任表，绑定一个文件。
pub struct TrustStore {
    path: PathBuf,
    hosts: BTreeMap<String, Entry>,
}

impl TrustStore {
    /// 打开（或视为空的）存储。文件不存在按空表处理；解析失败报错，不覆盖。
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, TrustError> {
        let path = path.into();

        let hosts = match fs::read_to_string(&path) {
            Ok(text) => {
                let parsed: FileFormat =
                    serde_json::from_str(&text).map_err(|err| TrustError::Corrupt {
                        path: path.clone(),
                        detail: err.to_string(),
                    })?;

                if parsed.version != FORMAT_VERSION {
                    return Err(TrustError::Corrupt {
                        path: path.clone(),
                        detail: format!(
                            "格式版本 {} 不受支持（当前 {FORMAT_VERSION}）",
                            parsed.version
                        ),
                    });
                }

                parsed.hosts
            }

            Err(err) if err.kind() == io::ErrorKind::NotFound => BTreeMap::new(),

            Err(err) => return Err(TrustError::Io(err)),
        };

        Ok(Self { path, hosts })
    }

    /// 默认路径：`%LOCALAPPDATA%\PeerLineData\client\known_hosts.json`。
    ///
    /// 与证书目录（`…\PeerLineData\certs`）分开：身份与信任是两件事，
    /// 换证书不应该顺带把信任记录一起删掉，反之亦然。
    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("PeerLineData")
            .join("client")
            .join(TRUST_FILE_NAME)
    }

    /// 存储文件位置，出错时用于提示"删哪个文件"。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 已记录的指纹。
    pub fn expected(&self, host: &str) -> Option<&str> {
        self.hosts.get(host).map(|entry| entry.fingerprint.as_str())
    }

    /// 记录条数。
    pub fn len(&self) -> usize {
        self.hosts.len()
    }

    /// 是否为空表。
    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }

    /// 比对指纹，首次见到就落盘记录。
    ///
    /// 不一致时**不改写**记录：如果这是冒充，覆盖等于把证据换成攻击者的指纹。
    pub fn decide(&mut self, host: &str, actual: &str) -> Result<TrustDecision, TrustError> {
        let decision = decide_with(self.expected(host), actual)?;

        if decision == TrustDecision::FirstSeen {
            self.hosts.insert(
                host.to_owned(),
                Entry {
                    fingerprint: actual.to_owned(),
                    first_seen: time::OffsetDateTime::now_utc().unix_timestamp(),
                },
            );
            self.save()?;
        }

        Ok(decision)
    }

    /// 原子写回：先写 `.tmp`，再改名覆盖。
    fn save(&self) -> Result<(), TrustError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }

        let payload = serde_json::to_string_pretty(&FileFormat {
            version: FORMAT_VERSION,
            hosts: self.hosts.clone(),
        })
        .map_err(|err| TrustError::Corrupt {
            path: self.path.clone(),
            detail: err.to_string(),
        })?;

        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, payload)?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// 纯函数版的比对逻辑，便于单测覆盖三种分支而不碰文件系统。
pub fn decide_with(stored: Option<&str>, actual: &str) -> Result<TrustDecision, TrustError> {
    match stored {
        None => Ok(TrustDecision::FirstSeen),
        Some(expected) if expected == actual => Ok(TrustDecision::Known),
        Some(expected) => Err(TrustError::Mismatch {
            expected: expected.to_owned(),
            actual: actual.to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("系统时间早于 1970")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "peerline-trust-{tag}-{}-{nanos}.json",
            std::process::id()
        ))
    }

    #[test]
    fn first_sight_records_and_second_sight_matches() {
        let path = temp_path("first");
        let mut store = TrustStore::open(&path).expect("空存储应能打开");

        assert_eq!(
            store.decide("127.0.0.1:9000", "aaaa").expect("首次应成功"),
            TrustDecision::FirstSeen
        );
        assert_eq!(store.expected("127.0.0.1:9000"), Some("aaaa"));
        assert!(path.is_file(), "首次记录必须落盘");

        // 重新打开，验证真的写进了文件而不是只在内存里
        let mut reopened = TrustStore::open(&path).expect("应能重新打开");
        assert_eq!(
            reopened.decide("127.0.0.1:9000", "aaaa").expect("应匹配"),
            TrustDecision::Known
        );

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn mismatch_keeps_the_original_record() {
        let path = temp_path("mismatch");
        let mut store = TrustStore::open(&path).expect("空存储应能打开");
        store.decide("host", "aaaa").expect("首次应成功");

        match store.decide("host", "bbbb") {
            Err(TrustError::Mismatch { expected, actual }) => {
                assert_eq!((expected.as_str(), actual.as_str()), ("aaaa", "bbbb"));
            }
            other => panic!("应报 Mismatch，实际是 {other:?}"),
        }

        // 关键：不能把攻击者的指纹覆盖上去
        assert_eq!(store.expected("host"), Some("aaaa"));

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn corrupt_file_is_reported_not_reset() {
        let path = temp_path("corrupt");
        fs::write(&path, "{ 这不是 JSON").expect("写坏文件失败");

        match TrustStore::open(&path) {
            Err(TrustError::Corrupt { .. }) => {}
            Err(other) => panic!("应报 Corrupt，实际是 {other:?}"),
            Ok(_) => panic!("损坏的文件不应被当成空存储打开"),
        }

        // 文件原样保留：自动清空会掩盖"信任记录被人动过"这件事
        assert!(path.is_file());

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn unsupported_version_is_rejected() {
        let path = temp_path("version");
        fs::write(&path, r#"{"version":99,"hosts":{}}"#).expect("写文件失败");

        match TrustStore::open(&path) {
            Err(TrustError::Corrupt { detail, .. }) => assert!(detail.contains("99")),
            Err(other) => panic!("应报 Corrupt，实际是 {other:?}"),
            Ok(_) => panic!("版本不受支持时不应打开"),
        }

        let _ = fs::remove_file(&path);
    }
}
