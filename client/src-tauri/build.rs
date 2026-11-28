fn main() {
    // 生成 Tauri 的上下文代码（读取 tauri.conf.json、嵌入图标与权限清单）。
    // 配置写错时错误会在这一步暴露，而不是等到运行时白屏。
    tauri_build::build()
}
