//! PeerLine 桌面客户端。
//!
//! 这一层目前只负责创建窗口。网络（控制通道 / P2P）、信任存储与本地数据库
//! 按里程碑逐个接入：T0.8 接控制通道与 TOFU 指纹，M3 接 P2P，M1 接数据库。
//!
//! 界面与 Rust 的边界：Vue 只能通过 `client/src/api/tauri.ts` 调这里的命令，
//! 事件名统一 `域:动作`（如 `msg:new`），不要直接把内部结构体丢给前端。

/// 启动应用。`main.rs` 只调用它，业务逻辑留在 lib 里便于后续测试与复用。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .run(tauri::generate_context!())
        .expect("Tauri 应用启动失败：检查 tauri.conf.json 与窗口配置");
}
