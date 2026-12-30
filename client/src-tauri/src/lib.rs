//! Cheers 桌面客户端。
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

use tauri::Manager;

/// 同机多开时把窗口错开 40 px × 档位。
///
/// 每个窗口都按 `tauri.conf.json` 的 `center: true` 落屏，不错开就完全重叠：
/// 用户在桌面上连点图标时，看到的是"什么都没发生"，只会继续点。
/// 主窗口（无档案）档位为 0，位置不动；移出屏幕也不致命（窗口还能用任务栏找回）。
fn shift_window(app: &tauri::AppHandle) {
    let index = config::window_index();
    if index <= 0 {
        return;
    }

    if let Some(window) = app.get_webview_window("main") {
        if let Ok(position) = window.outer_position() {
            let delta = 40 * index;
            let _ = window.set_position(tauri::PhysicalPosition::new(
                position.x + delta,
                position.y + delta,
            ));
        }
    }
}

/// 启动应用。`main.rs` 只调用它，业务逻辑留在 lib 里便于测试与复用。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 信任存储路径在启动时算一次：之后所有探测都写同一个文件。
    // 路径按 `PEERLINE_PROFILE` 分档案，同机多实例不会互相覆盖（见 config.rs）。
    let trust_path = config::trust_path();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(commands::AppState::new(trust_path))
        // 窗口创建完再挪：此时 center 已生效，读到的是真实位置。
        .setup(|app| {
            shift_window(app.handle());
            Ok(())
        })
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
            commands::send_read_receipt,
            commands::history,
            commands::delete_message,
            commands::delete_conversation,
            commands::clear_all_messages,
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
            auth::auth_change_password,
            auth::auth_last_username,
            auth::auth_resume
        ])
        .run(tauri::generate_context!())
        .expect("Tauri 应用启动失败：检查 tauri.conf.json 与窗口配置");
}
