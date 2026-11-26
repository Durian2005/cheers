//! PeerLine 信令服务端。
//!
//! 职责边界（见 docs/architecture.md）：
//! - 鉴权、好友关系、在线状态、端点目录
//! - **不接触消息正文**：聊天内容只在客户端之间直连传输
//!
//! 当前阶段 M0/T0.1：只验证 workspace 能构建、二进制能起。

fn main() {
    println!("peerline-server");
}
