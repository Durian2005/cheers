//! 契约样本测试：Rust 与 C# 两侧读同一批 JSON（`docs/protocol/fixtures/`）。
//!
//! 断言三件事：
//! 1. 每个样本都能按 `type` 解成对应消息；
//! 2. 再编回去与原 `body` 语义相等（可选字段写 `null` 与省略视为同义）；
//! 3. 样本覆盖了 `msg` 模块声明的全部类型 —— 新增消息却忘了补样本时，这里会红。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use peerline_protocol::msg::{ControlMsg, P2pMsg};
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/protocol/fixtures")
}

fn sample_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("读取样本目录 {} 失败：{e}", dir.display()))
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort();
    files
}

/// 可选字段在样本里可以省略，也可以显式写 `null`；比较前统一去掉 `null`。
fn strip_nulls(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(_, child)| !child.is_null())
                .map(|(key, child)| (key.clone(), strip_nulls(child)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(strip_nulls).collect()),
        other => other.clone(),
    }
}

/// 该 type 是否属于控制通道。
///
/// 控制通道的编号**不连续**：1–19 是基础段，20–49 属于 P2P，50–59 是 P2P 身份反查，
/// 60–69 是好友域扩展，70–79 是账号扩展（见 `docs/protocol.md` §3.2 / §3.3 与 §6 的编号分段落约定）。
/// 所以这里必须按段落判断 —— 写成 `ty <= 19` 会把 50/51 与 60–73 误送进 P2P 解码器直接失败。
/// C# 侧的 `ContractTests` 用同样的段落划分，两处注释互相指认。
fn is_control(ty: u8) -> bool {
    ty <= 19 || (50..=59).contains(&ty) || (60..=69).contains(&ty) || (70..=79).contains(&ty)
}

fn check(dir_name: &str, expected_types: &[u8]) {
    let dir = fixtures_dir().join(dir_name);
    let files = sample_files(&dir);
    assert!(!files.is_empty(), "{dir_name} 目录里没有样本");

    let mut seen = BTreeSet::new();

    for file in &files {
        let raw = fs::read(file).unwrap_or_else(|e| panic!("读取 {} 失败：{e}", file.display()));
        let sample: Value = serde_json::from_slice(&raw)
            .unwrap_or_else(|e| panic!("{} 不是合法 JSON：{e}", file.display()));

        let ty = u8::try_from(
            sample
                .get("type")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| panic!("{} 缺少 type 字段", file.display())),
        )
        .unwrap_or_else(|_| panic!("{} 的 type 超出 u8 范围", file.display()));

        let body = sample
            .get("body")
            .cloned()
            .unwrap_or_else(|| panic!("{} 缺少 body 字段", file.display()));
        let body_bytes = serde_json::to_vec(&body).expect("body 无法重新序列化");

        let encoded = if is_control(ty) {
            ControlMsg::decode(ty, &body_bytes)
                .unwrap_or_else(|e| panic!("{} 解码失败：{e}", file.display()))
                .unwrap_or_else(|| panic!("{} 的 type={ty} 不是已定义的控制消息", file.display()))
                .encode()
                .expect("重新编码失败")
        } else {
            P2pMsg::decode(ty, &body_bytes)
                .unwrap_or_else(|e| panic!("{} 解码失败：{e}", file.display()))
                .unwrap_or_else(|| panic!("{} 的 type={ty} 不是已定义的 P2P 消息", file.display()))
                .encode()
                .expect("重新编码失败")
        };

        let roundtrip: Value = serde_json::from_slice(&encoded).expect("编码结果不是合法 JSON");
        assert_eq!(
            strip_nulls(&roundtrip),
            strip_nulls(&body),
            "样本 {} 往返后语义不一致",
            file.display()
        );

        seen.insert(ty);
    }

    let expected: BTreeSet<u8> = expected_types.iter().copied().collect();
    let missing: Vec<u8> = expected.difference(&seen).copied().collect();
    assert!(
        missing.is_empty(),
        "{dir_name} 缺少这些消息类型的样本：{missing:?}"
    );
    assert_eq!(
        seen, expected,
        "{dir_name} 出现了未在 msg 模块声明、或不该出现在该目录的 type"
    );
}

#[test]
fn control_fixtures_roundtrip() {
    assert_eq!(
        ControlMsg::ALL_TYPES.len(),
        34,
        "协议 §3 应有 34 种控制消息（19 基础段 + 2 身份反查 + 7 好友域扩展段 + 6 账号扩展段）"
    );
    check("control", ControlMsg::ALL_TYPES);
}

#[test]
fn p2p_fixtures_roundtrip() {
    assert_eq!(
        P2pMsg::ALL_TYPES.len(),
        13,
        "协议 §4 应有 13 种 JSON P2P 消息（含 25/26 心跳）"
    );
    check("p2p", P2pMsg::ALL_TYPES);
}
