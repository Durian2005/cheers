// Windows 下 release 版不弹控制台窗口；debug 版保留控制台，方便直接看日志。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    peerline_client_lib::run()
}
