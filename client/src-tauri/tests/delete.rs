//! 删除聊天记录（本机副本）验收：单条 / 整个会话 / 全部清空。
//!
//! 用**真 MongoDB**：删除的语义全在"库里剩下什么"，假 store 只能验证函数被调用过。
//! MongoDB 不可用时跳过而不是失败（与 chat.rs 同口径，CI 上没有 mongod）。
//!
//! 三个必须守住的性质：
//! 1. 删单条后 **会话摘要跟着重算**——否则列表继续显示已删内容，等于没删；
//! 2. 删到一条不剩 **摘要要消失**——会话该从列表里退场；
//! 3. 删掉的 `msgId` 仍能挡住重传——P2P 有 ACK 补发，硬删会让同一条"复活"。

// 中文用例名不满足 snake_case：测试专用，模块级放行。
#![allow(non_snake_case)]

mod common;

use peerline_client_lib::config;
use peerline_client_lib::store::local::StoredMessage;
use peerline_client_lib::store::LocalStore;

/// 每个用例一个独立库，跑完即弃。
async fn test_store(tag: &str) -> Option<LocalStore> {
    let db = format!("im_client_test_del_{tag}");
    let store = LocalStore::connect(&config::mongo_uri(), &db).await.ok()?;
    store.drop_database().await.ok()?;
    store.ensure_indexes().await.ok()?;
    Some(store)
}

fn text(msg_id: &str, conv_id: &str, content: &str, ts: i64) -> StoredMessage {
    StoredMessage {
        msg_id: msg_id.to_owned(),
        conv_id: conv_id.to_owned(),
        direction: "in".to_owned(),
        content: content.to_owned(),
        ts,
        status: "delivered".to_owned(),
        msg_type: "text".to_owned(),
        file_meta: None,
        burn_meta: None,
    }
}

#[tokio::test]
async fn 删单条_历史少一条且摘要跟着重算() {
    let Some(store) = test_store("one").await else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    store
        .insert_message("alice", &text("m1", "bob", "第一条", 1))
        .await
        .unwrap();
    store
        .insert_message("alice", &text("m2", "bob", "第二条", 2))
        .await
        .unwrap();
    store
        .touch_conversation("alice", "bob", 2, "第二条", 0)
        .await
        .unwrap();

    let conv = store.delete_message("alice", "m2").await.unwrap();
    assert_eq!(conv.as_deref(), Some("bob"), "应带回归属会话");

    let history = store.history("alice", "bob", None, 50).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].msg_id, "m1");

    // 摘要必须指向剩下的那条，否则列表里还显示着"第二条"——用户会以为没删掉。
    let conversations = store.list_conversations("alice").await.unwrap();
    assert_eq!(conversations.len(), 1);
    assert_eq!(conversations[0].last_preview, "第一条");
}

#[tokio::test]
async fn 删到一条不剩_会话摘要消失() {
    let Some(store) = test_store("empty").await else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    store
        .insert_message("alice", &text("m1", "bob", "唯一一条", 1))
        .await
        .unwrap();
    store
        .touch_conversation("alice", "bob", 1, "唯一一条", 0)
        .await
        .unwrap();

    store.delete_message("alice", "m1").await.unwrap();

    assert!(store
        .history("alice", "bob", None, 50)
        .await
        .unwrap()
        .is_empty());
    assert!(
        store.list_conversations("alice").await.unwrap().is_empty(),
        "没有消息了，会话不该还留在列表里"
    );
}

#[tokio::test]
async fn 删除不存在的消息返回None() {
    let Some(store) = test_store("ghost").await else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    assert!(store
        .delete_message("alice", "no-such-msg")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn 删掉的msgId仍能挡住重传() {
    let Some(store) = test_store("dup").await else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    let message = text("m1", "bob", "会被删的一条", 1);
    assert!(store.insert_message("alice", &message).await.unwrap());
    store.delete_message("alice", "m1").await.unwrap();

    // 对方没收到 ACK 时会重发同一条：软删除保留了 msgId，插入应当被判为"已存在"，
    // 而不是把它重新插回来——否则用户删掉的记录会自己冒出来。
    assert!(
        !store.insert_message("alice", &message).await.unwrap(),
        "已删除的消息被重传时不应重新插入"
    );
    assert!(store
        .history("alice", "bob", None, 50)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn 删整个会话_只影响该会话() {
    let Some(store) = test_store("conv").await else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    store
        .insert_message("alice", &text("m1", "bob", "给 bob 一", 1))
        .await
        .unwrap();
    store
        .insert_message("alice", &text("m2", "bob", "给 bob 二", 2))
        .await
        .unwrap();
    store
        .insert_message("alice", &text("m3", "carol", "给 carol", 3))
        .await
        .unwrap();
    store
        .touch_conversation("alice", "bob", 2, "给 bob 二", 0)
        .await
        .unwrap();
    store
        .touch_conversation("alice", "carol", 3, "给 carol", 0)
        .await
        .unwrap();

    let deleted = store.delete_conversation("alice", "bob").await.unwrap();
    assert_eq!(deleted, 2);

    assert!(store
        .history("alice", "bob", None, 50)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        store
            .history("alice", "carol", None, 50)
            .await
            .unwrap()
            .len(),
        1,
        "别的会话一条都不能少"
    );

    let conversations = store.list_conversations("alice").await.unwrap();
    assert_eq!(conversations.len(), 1);
    assert_eq!(conversations[0].peer_id, "carol");
}

#[tokio::test]
async fn 清空全部_两个会话都清且不碰别人的数据() {
    let Some(store) = test_store("all").await else {
        eprintln!("跳过：MongoDB 不可用");
        return;
    };

    store
        .insert_message("alice", &text("m1", "bob", "一", 1))
        .await
        .unwrap();
    store
        .insert_message("alice", &text("m2", "carol", "二", 2))
        .await
        .unwrap();
    store
        .insert_message("bob", &text("m3", "alice", "别人的消息", 3))
        .await
        .unwrap();
    store
        .touch_conversation("alice", "bob", 1, "一", 0)
        .await
        .unwrap();
    store
        .touch_conversation("alice", "carol", 2, "二", 0)
        .await
        .unwrap();

    let deleted = store.clear_all_messages("alice").await.unwrap();
    assert_eq!(deleted, 2);

    assert!(store.list_conversations("alice").await.unwrap().is_empty());
    assert!(store
        .history("alice", "bob", None, 50)
        .await
        .unwrap()
        .is_empty());
    assert!(store
        .history("alice", "carol", None, 50)
        .await
        .unwrap()
        .is_empty());

    // ownerId 是隔离键：清空 alice 不该动到 bob 自己的那份。
    assert_eq!(
        store.history("bob", "alice", None, 50).await.unwrap().len(),
        1,
        "清空 alice 的记录不能把 bob 的也删了"
    );
}
