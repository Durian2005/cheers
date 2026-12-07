//! 客户端运行时配置：本地库名与连接串。
//!
//! 只有一个开关：`PEERLINE_PROFILE`。它决定本地库名，用于**同机多实例**
//! （演示三端并发时每个实例必须有独立的库，否则三个客户端会互相看到对方的会话）。
//!
//! 不提供命令行参数：Tauri 的窗口进程拿不到稳定的参数入口，环境变量在
//! `scripts/e2e-m3-chat.mjs` 里和 `WEBVIEW2_USER_DATA_FOLDER` 一样好设。

/// 默认本地库名。
pub const DEFAULT_DB: &str = "im_client";

/// 默认 MongoDB 连接串。
pub const DEFAULT_MONGO_URI: &str = "mongodb://127.0.0.1:27017";

/// 当前的本地库名。
///
/// `PEERLINE_PROFILE=b` → `im_client_b`；未设置或为空 → [`DEFAULT_DB`]。
/// 档名会做字符清洗：库名里出现 `.`/`/`/空格` 会被 MongoDB 拒绝，
/// 而失败发生在"登录后第一句话发不出去"这种难看的位置。
pub fn db_name() -> String {
    match std::env::var("PEERLINE_PROFILE") {
        Ok(profile) if !profile.trim().is_empty() => {
            format!("{DEFAULT_DB}_{}", sanitize(&profile))
        }
        _ => DEFAULT_DB.to_owned(),
    }
}

/// 连接串。允许用 `PEERLINE_MONGO_URI` 指向非本机实例（CI 或另一台机器）。
pub fn mongo_uri() -> String {
    std::env::var("PEERLINE_MONGO_URI")
        .ok()
        .filter(|uri| !uri.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_MONGO_URI.to_owned())
}

/// 只保留字母、数字、下划线与短横，其余替换成 `_`。
fn sanitize(profile: &str) -> String {
    profile
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// 当前档案名（清洗后）；未设置时为 `None`。
fn profile() -> Option<String> {
    std::env::var("PEERLINE_PROFILE")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(|value| sanitize(&value))
}

/// `%LOCALAPPDATA%\PeerLineData`。环境变量缺失时退回临时目录（与协议 crate 同口径）。
fn data_root() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("PeerLineData")
}

/// 本机身份（自签证书 + 私钥）所在目录。
///
/// **必须按档案分开**。默认路径下多个实例共用同一张证书，而服务端的
/// `fingerprint → userId` 反向索引是「一张证书对应一个人」——三个实例同证书时，
/// 后登录的会把前一个的归属覆盖掉，表现为「好友明明在线却连不上」，
/// 日志里是 `identity_mismatch`，看着像身份校验坏了，其实是共用证书。
pub fn identity_dir() -> std::path::PathBuf {
    match profile() {
        Some(tag) => data_root().join(format!("certs-{tag}")),
        None => data_root().join("certs"),
    }
}

/// 信任存储（服务端指纹）路径，同样按档案分开：并发写同一个文件会互相覆盖。
pub fn trust_path() -> std::path::PathBuf {
    match profile() {
        Some(tag) => data_root().join(format!("client-{tag}")),
        None => data_root().join("client"),
    }
    // 文件名与 `TrustStore` 共用同一个常量，避免两处字面量各自漂移。
    .join(crate::trust::TRUST_FILE_NAME)
}

/// 传输文件的落盘根目录：`%LOCALAPPDATA%\PeerLineData\profiles\<档案>\files`。
///
/// **必须按档案分开**：多实例（同机多账号）共用一个目录时，A 收的文件出现在 B 的
/// 「打开文件夹」里——路径指向别的账号的数据目录，界面上像数据串号。
/// 最终文件再按 `<sha256前16>\<净化文件名>` 分目录：同名不同内容互不覆盖（data-model §3.4）。
///
/// `PEERLINE_FILES_DIR` 允许整体重定向（集成测试用它避免写进真实数据目录）；
/// 与 `PEERLINE_MONGO_URI` 同一套口径。
pub fn files_dir() -> std::path::PathBuf {
    if let Ok(redirect) = std::env::var("PEERLINE_FILES_DIR") {
        if !redirect.trim().is_empty() {
            return std::path::PathBuf::from(redirect);
        }
    }

    match profile() {
        Some(tag) => data_root().join("profiles").join(tag).join("files"),
        None => data_root().join("profiles").join("default").join("files"),
    }
}

/// 当前窗口的错开档位：`w1` → 1、`w2` → 2，主窗口（无档案）→ 0。
///
/// 用途只有一个：同机多开时把窗口挪开。没有它时每个窗口都按 tauri.conf 的
/// `center: true` 落在屏幕正中，完全重叠——用户点一下图标看不出「又开了一个」，
/// 只会继续点，堆出一屏一模一样的窗口。
pub fn window_index() -> i32 {
    match profile() {
        Some(tag) if tag.starts_with('w') => tag[1..].parse::<i32>().unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_replaces_illegal_chars() {
        assert_eq!(sanitize("b"), "b");
        assert_eq!(sanitize(" user 2 "), "user_2");
        assert_eq!(sanitize("a.b/c"), "a_b_c");
    }

    #[test]
    fn db_name_follows_profile() {
        // 环境变量是进程级的，测试里改它会影响别的用例 —— 只测纯函数部分，
        // 真正的"读环境变量"行为由 `PEERLINE_PROFILE=b` 的集成测试覆盖。
        assert_eq!(format!("{DEFAULT_DB}_{}", sanitize("b")), "im_client_b");
        assert_eq!(DEFAULT_DB, "im_client");
    }
}
