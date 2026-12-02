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
