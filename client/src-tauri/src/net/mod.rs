//! 网络层。控制通道分两条入口：
//!
//! - [`ctrl`]：一次性探测（T0.8 验收资产，保留）与共享的 TLS 建连；
//! - [`ctrl_session`]：常驻会话——登录、心跳、断线自动重连（T1.4）。
//!
//! P2P 直连放 `net/p2p.rs`（M3）。
//! 分层原则：本模块只管"连上、握手、收发帧"，不解析业务语义 ——
//! 消息该谁处理由 `commands` / 上层决定。

pub mod ctrl;
pub mod ctrl_session;
pub mod file;
pub mod p2p;
pub mod session;
