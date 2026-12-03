//! 闪照落库与焚毁的本地库验收（T4.7）。
//!
//! 只测 **store + crypto** 这一段，不起 TLS：这里要证明的是两条承诺——
//! "库里搜不到明文"和"已焚毁的不会被重新写回来"，
//! 它们都发生在落库层，跟网络无关。
//!
//! 走真 MongoDB；不可用时跳过（与 `chat.rs` 同一口径：环境缺依赖不算功能坏）。

#![allow(non_snake_case)]

use peerline_client_lib::config;
use peerline_client_lib::crypto;
use peerline_client_lib::store::local::{BurnMeta, EncBlob, MessageStatus, StoredMessage};
use peerline_client_lib::store::LocalStore;

/// 连一个测试专用库（每用例独立库名，跑完即清）。
async fn test_store(tag: &str) -> Option<LocalStore> {
    let db = format!("im_client_test_burn_{tag}");
    let store = LocalStore::connect(&config::mongo_uri(), &db).await.ok()?;
    store.drop_database().await.ok()?;
    store.ensure_indexes().await.ok()?;
    Some(store)
}

/// 按接收方的落库形态造一条闪照：`content` 空、密文进 `enc`。
fn sealed_message(msg_id: &str, plain: &str) -> StoredMessage {
    let key = crypto::generate_key();
    let iv = crypto::generate_iv();
    let mut seal = crypto::SealSession::new(&key, &iv).expect("建会话");
    let cipher = seal.seal_first(plain.as_bytes()).expect("加密");

    StoredMessage {
        msg_id: msg_id.to_owned(),
        conv_id: "bob".to_owned(),
        direction: "in".to_owned(),
        content: String::new(),
        ts: 1_760_000_000_000,
        status: MessageStatus::Delivered.as_str().to_owned(),
        msg_type: "text".to_owned(),
        file_meta: None,
        burn_meta: Some(BurnMeta {
            burned_at: None,
            reveal_sec: Some(crypto::reveal_sec_for(plain.chars().count())),
            enc: Some(EncBlob {
                alg: "A256GCM".to_owned(),
                cipher: Some(crypto::to_base64(&cipher)),
                key: crypto::to_base64(&key),
                iv: crypto::to_base64(&iv),
                len: plain.chars().count() as i64,
            }),
        }),
    }
}

#[tokio::test]
async fn 闪照落库后库里没有明文_但能解回原文() {
    let Some(store) = test_store("plaintext").await else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    let plain = "这条内容不该出现在库里";
    let message = sealed_message("burn-1", plain);
    assert!(store.insert_message("alice", &message).await.unwrap());

    // 1. 读回的形态：content 必须为空，密文与解密材料都在。
    let payload = store
        .burn_payload("alice", "burn-1")
        .await
        .unwrap()
        .expect("应是闪照");
    let enc = payload.enc.expect("应有解密材料");
    assert!(enc.cipher.as_ref().is_some_and(|value| !value.is_empty()));
    assert_eq!(
        enc.len,
        plain.chars().count() as i64,
        "遮罩长度要与原文字符数一致"
    );
    assert_eq!(payload.burned_at, None, "还没看过不该有焚毁时间");

    // 2. 解回来必须是原文（说明 key/iv/seq 口径一致）。
    let key = crypto::from_base64(&enc.key).expect("key");
    let iv = crypto::from_base64(&enc.iv).expect("iv");
    let cipher = crypto::from_base64(enc.cipher.as_ref().unwrap()).expect("cipher");
    let opened = crypto::open_chunk(&key, &iv, 0, &cipher).expect("解密");
    assert_eq!(String::from_utf8(opened).unwrap(), plain);
}

#[tokio::test]
async fn 焚毁后重投不再落库_文档只剩占位() {
    let Some(store) = test_store("burned").await else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    let message = sealed_message("burn-2", "只看一次");
    assert!(store.insert_message("alice", &message).await.unwrap());

    let burned = store.burn_message("alice", "burn-2").await.unwrap();
    assert!(burned.is_some(), "第一次焚毁应拿到旧记录");
    assert!(store.is_burned("alice", "burn-2").await.unwrap());

    // 焚毁后的文档：content 空、burnedAt 有值。
    let payload = store
        .burn_payload("alice", "burn-2")
        .await
        .unwrap()
        .expect("仍是闪照记录");
    assert!(payload.burned_at.is_some(), "应记录焚毁时间");

    // 重投同一条（网络重传）：唯一索引拦下，不新增文档、不改字段。
    let again = sealed_message("burn-2", "只看一次");
    assert!(
        !store.insert_message("alice", &again).await.unwrap(),
        "重复 msgId 必须被去重"
    );

    // 再焚毁一次是幂等的：返回 None，不把 burnedAt 往后推。
    assert!(store
        .burn_message("alice", "burn-2")
        .await
        .unwrap()
        .is_none());

    // 再有：清理残留（删文件成功后调）之后，enc 应消失，但 burnedAt 仍在。
    store.clear_burn_residue("alice", "burn-2").await.unwrap();
    let payload = store
        .burn_payload("alice", "burn-2")
        .await
        .unwrap()
        .unwrap();
    assert!(payload.enc.is_none(), "残留清理后不保留解密材料");
    assert!(payload.burned_at.is_some(), "焚毁时间要留着");
}

#[tokio::test]
async fn 超过24小时未查看的闪照会被扫出来() {
    let Some(store) = test_store("expired").await else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    let mut old = sealed_message("burn-old", "昨天的闪照");
    // 25 小时前。
    old.ts = 1_760_000_000_000 - 25 * 60 * 60 * 1000;

    let fresh = sealed_message("burn-fresh", "刚发的闪照");
    assert!(store.insert_message("alice", &old).await.unwrap());
    assert!(store.insert_message("alice", &fresh).await.unwrap());

    let cutoff = 1_760_000_000_000 - 24 * 60 * 60 * 1000;
    let expired = store.expired_burns("alice", cutoff, 100).await.unwrap();

    assert_eq!(expired.len(), 1, "只有过期那条该被扫到");
    assert_eq!(expired[0].msg_id, "burn-old");
}
