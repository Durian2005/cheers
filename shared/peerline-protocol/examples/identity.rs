//! 手工验收：加载或生成本机身份，打印目录与指纹。
//!
//! 用法：
//! ```text
//! cargo run -p peerline-protocol --example identity [目录]
//! ```
//! 连续运行两次，指纹应完全相同；删掉目录再运行，指纹应变化。

use std::path::PathBuf;

use peerline_protocol::identity::Identity;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let directory = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(Identity::default_client_dir);

    let identity = Identity::load_or_create(&directory)?;

    println!("identity dir = {}", directory.display());
    println!("fingerprint  = {}", identity.fingerprint());
    Ok(())
}
