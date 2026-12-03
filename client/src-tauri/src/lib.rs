//! PeerLine 桌面客户端。
//!
//! 网络（控制通道 / P2P）、信任存储与本地数据库按里程碑逐个接入：
//! T0.8 已接控制通道探测与 TOFU 指纹，M1 接常驻连接与账号，M3 接 P2P，M4 接文件。
//!
//! 界面与 Rust 的边界：Vue 只能通过 `client/src/api/tauri.ts` 调这里的命令，
//! 事件名统一 `域:动作`（如 `msg:new`），不要直接把内部结构体丢给前端。

pub mod auth;
pub mod commands;
pub mod config;
pub mod crypto;
pub mod events;
pub mod net;
pub mod store;
pub mod trust;

/// 启动应用。`main.rs` 只调用它，业务逻辑留在 lib 里便于测试与复用。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 信任存储路径在启动时算一次：之后所有探测都写同一个文件。
    // 路径按 `PEERLINE_PROFILE` 分档案，同机多实例不会互相覆盖（见 config.rs）。
    let trust_path = config::trust_path();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(commands::AppState::new(trust_path))
        .invoke_handler(tauri::generate_handler![
            commands::ping_server,
            commands::friend_search,
            commands::friend_add,
            commands::friend_pending,
            commands::friend_accept,
            commands::friend_reject,
            commands::friend_list,
            commands::p2p_ensure_session,
            commands::send_text,
            commands::send_typing,
            commands::history,
            commands::conversations,
            commands::mark_read,
            commands::queued_count,
            commands::send_file,
            commands::accept_file,
            commands::reject_file,
            commands::cancel_file,
            commands::open_path,
            commands::read_image_preview,
            commands::settings_get,
            commands::settings_set,
            commands::profile_update,
            commands::identity_fingerprint,
            commands::reveal_burn_text,
            commands::reveal_burn_image,
            commands::burn_message,
            commands::purge_expired_burns,
            auth::auth_register,
            auth::auth_login,
            auth::auth_logout,
            auth::auth_last_username
        ])
        .run(tauri::generate_context!())
        .expect("Tauri 应用启动失败：检查 tauri.conf.json 与窗口配置");
}
