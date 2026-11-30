//!
//! 中文用例名不满足 snake_case：测试专用，模块级放行。
#![allow(non_snake_case)]

//! `auth.rs` 的测试。分三层：
//!
//! 1. **对拍**：`derive_stage1` 的输出与 `scripts/init-db.js` 里的 `DEMO_STAGE1_*`
//!    常量**逐字符**一致。这两个常量是 T1.0 重播种时由 Node 生成、Python 独立复算过
//!    的基准——Rust 侧能复算出同一串，意味着"客户端哈希 ↔ 服务端落库"整条链闭合。
//!    ⚠️ 改派生参数（前缀/迭代数/长度）必须三处同步：init-db.js、data-model §5、这里。
//! 2. **本地校验**：正反例覆盖。这些校验在命令入口执行，不通过就不发起网络请求。
//! 3. **注册端到端**：真 TLS 服务端（测试进程内起）回 REGISTER_RESULT，
//!    断言客户端发的帧内容与服务端结果的转换。

use std::sync::{Arc, Mutex as StdMutex};

use peerline_client_lib::auth::{
    derive_salt, derive_stage1, load_last_username, register_once, save_last_username,
    validate_login, validate_registration,
};
use peerline_protocol::frame::{read_frame, write_frame, Header};
use peerline_protocol::identity::Identity;
use peerline_protocol::msg::{ControlMsg, Register, RegisterResult};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

mod common;
use common::{server_config, TempDir};

/// 与 `scripts/init-db.js` 的 `DEMO_STAGE1_A` 同源（对拍基准，不落库）。
const DEMO_STAGE1_A: &str =
    "pbkdf2$10000$X52Ck5RqWH+wMQYIrx/sxw==$BOvyliuAauNfFyRZfx7VPEnQoNjkLC0S0XZixm/Zwp8=";
/// 与 `scripts/init-db.js` 的 `DEMO_STAGE1_B` 同源。
const DEMO_STAGE1_B: &str =
    "pbkdf2$10000$OVbVWwU0z1Lhiy7WhRb7Pg==$RKdliW6bY9m6/rcV+p8SCNM9ocXyyLYG2KsCSWSVxLM=";
/// demo_a 的盐A（init-db.js 里 stage1 串的盐段）。
const DEMO_SALT_A_B64: &str = "X52Ck5RqWH+wMQYIrx/sxw==";

const DEMO_PASSWORD: &str = "Demo#2026";

// ---------------------------------------------------------------------------
// 第一层：与建库脚本对拍
// ---------------------------------------------------------------------------

#[tokio::test]
async fn 对拍_demo_a_的_stage1_逐字符一致() {
    assert_eq!(
        derive_stage1("demo_a", DEMO_PASSWORD),
        DEMO_STAGE1_A,
        "Rust 派生与 init-db.js 常量不一致：改了派生参数？三处同步见本文件头注释"
    );
}

#[tokio::test]
async fn 对拍_demo_b_的_stage1_逐字符一致() {
    assert_eq!(derive_stage1("demo_b", DEMO_PASSWORD), DEMO_STAGE1_B);
}

#[tokio::test]
async fn 盐派生_与建库脚本的盐段一致() {
    use base64::engine::general_purpose::STANDARD as B64;
    use base64::Engine as _;
    assert_eq!(B64.encode(derive_salt("demo_a")), DEMO_SALT_A_B64);
}

#[tokio::test]
async fn 同一密码不同用户名_stage1_不同() {
    // 确定性派生让盐随用户名变化：同密码的两个账号 stage1 必须不同，
    // 否则服务端能从落库串看出"这两个号同密码"。
    let a = derive_stage1("alice_1", DEMO_PASSWORD);
    let b = derive_stage1("alice_2", DEMO_PASSWORD);
    assert_ne!(a, b);
    // 确定性：同一输入重复派生结果一致（跨机登录的前提）。
    assert_eq!(derive_stage1("alice_1", DEMO_PASSWORD), a);
}

// ---------------------------------------------------------------------------
// 第二层：本地校验
// ---------------------------------------------------------------------------

#[test]
fn 登录校验_正例通过() {
    assert_eq!(validate_login("demo_a", DEMO_PASSWORD), None);
}

#[test]
fn 登录校验_用户名反例不发网络() {
    // 太短（2 位）
    assert_eq!(
        validate_login("ab", "longenough1"),
        Some("invalid_username")
    );
    // 太长（21 位）
    assert_eq!(
        validate_login("a".repeat(21).as_str(), "longenough1"),
        Some("invalid_username")
    );
    // 非法字符
    assert_eq!(
        validate_login("demo-a", "longenough1"),
        Some("invalid_username")
    );
    // 中文用户名
    assert_eq!(
        validate_login("演示甲", "longenough1"),
        Some("invalid_username")
    );
}

#[test]
fn 登录校验_密码反例不发网络() {
    assert_eq!(
        validate_login("demo_a", "7chars!"),
        Some("invalid_password")
    );
    assert_eq!(validate_login("demo_a", ""), Some("invalid_password"));
}

#[test]
fn 注册校验_昵称规则与服务端一致() {
    // 空 / 全空白
    assert_eq!(
        validate_registration("demo_a", "longenough1", "   "),
        Some("invalid_nickname")
    );
    // 24 字符合法（服务端上限）
    let ok_24 = "昵".repeat(24);
    assert_eq!(validate_registration("demo_a", "longenough1", &ok_24), None);
    // 25 字符拒绝
    let bad_25 = "昵".repeat(25);
    assert_eq!(
        validate_registration("demo_a", "longenough1", &bad_25),
        Some("invalid_nickname")
    );
    // trim 后非空即合法
    assert_eq!(
        validate_registration("demo_a", "longenough1", " 演示甲 "),
        None
    );
}

// ---------------------------------------------------------------------------
// session.json（FR-A5：只记住用户名）
// ---------------------------------------------------------------------------

#[test]
fn session文件_保存与读取往返() {
    let dir = TempDir::new("auth-session");
    let path = dir.path().join("session.json");

    assert_eq!(load_last_username(&path), None, "文件不存在应返回 None");

    save_last_username(&path, "demo_a").expect("保存失败");
    assert_eq!(load_last_username(&path), Some("demo_a".to_owned()));

    // 覆盖写：换账号后记住的是新名字
    save_last_username(&path, "demo_b").expect("覆盖保存失败");
    assert_eq!(load_last_username(&path), Some("demo_b".to_owned()));
}

#[test]
fn session文件_损坏或为空_一律返回None且不报错() {
    let dir = TempDir::new("auth-session");
    let path = dir.path().join("session.json");

    std::fs::write(&path, "这不是JSON{{{").expect("写入失败");
    assert_eq!(load_last_username(&path), None, "损坏文件应返回 None");

    std::fs::write(&path, r#"{"version":1,"username":""}"#).expect("写入失败");
    assert_eq!(load_last_username(&path), None, "空用户名应返回 None");
}

// ---------------------------------------------------------------------------
// 第三层：注册端到端（真 TLS 服务端）
// ---------------------------------------------------------------------------

/// 起一个只服务一次注册往返的 TLS 服务端：
/// 读一帧 REGISTER（记入 `seen`）→ 回指定的 REGISTER_RESULT → 关闭。
async fn spawn_register_server(
    identity: &Identity,
    reply: RegisterResult,
    seen: Arc<StdMutex<Vec<Register>>>,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定失败");
    let addr = listener.local_addr().expect("读取地址失败").to_string();
    let acceptor = TlsAcceptor::from(server_config(identity));

    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.expect("accept 失败");
        let mut stream = match acceptor.accept(tcp).await {
            Ok(stream) => stream,
            Err(_) => return,
        };

        if let Ok((header, payload)) = read_frame(&mut stream).await {
            if let Ok(Some(ControlMsg::Register(reg))) = ControlMsg::decode(header.ty, &payload) {
                seen.lock().expect("seen 锁中毒").push(reg);
                let reply_msg = ControlMsg::RegisterResult(reply);
                if let Ok(body) = reply_msg.encode() {
                    let header = Header::new(reply_msg.ty(), body.len() as u32);
                    let _ = write_frame(&mut stream, header, &body).await;
                }
            }
        }
        let _ = stream.shutdown().await;
    });

    addr
}

#[tokio::test]
async fn 注册_端到端_被拒_回协议错误码1002() {
    let dir = TempDir::new("auth-register");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let seen: Arc<StdMutex<Vec<Register>>> = Arc::new(StdMutex::new(Vec::new()));

    let addr = spawn_register_server(
        &identity,
        RegisterResult {
            ok: false,
            code: Some(1002),
            message: Some("用户名已被占用".to_owned()),
        },
        seen.clone(),
    )
    .await;

    let stage1 = derive_stage1("new_user", DEMO_PASSWORD);
    let outcome = register_once(
        &addr,
        &dir.path().join("known_hosts.json"),
        "new_user",
        &stage1,
        "新用户",
    )
    .await
    .expect("register_once 不应返回 Err（网络层正常）");

    assert!(!outcome.ok);
    // 服务端错误码转字符串透传，前端按它映射文案
    assert_eq!(outcome.code.as_deref(), Some("1002"));
    assert_eq!(outcome.message.as_deref(), Some("用户名已被占用"));

    // 服务端视角：帧内容原样到达
    let seen = seen.lock().expect("seen 锁中毒");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].username, "new_user");
    assert_eq!(seen[0].nickname, "新用户");
    assert_eq!(
        seen[0].password_hash, stage1,
        "服务端收到的必须是派生串而非明文"
    );
}

#[tokio::test]
async fn 注册_端到端_成功() {
    let dir = TempDir::new("auth-register");
    let identity = Identity::load_or_create(dir.path()).expect("生成身份失败");
    let seen: Arc<StdMutex<Vec<Register>>> = Arc::new(StdMutex::new(Vec::new()));

    let addr = spawn_register_server(
        &identity,
        RegisterResult {
            ok: true,
            code: None,
            message: None,
        },
        seen.clone(),
    )
    .await;

    let stage1 = derive_stage1("fresh_user", DEMO_PASSWORD);
    let outcome = register_once(
        &addr,
        &dir.path().join("known_hosts.json"),
        "fresh_user",
        &stage1,
        "新人",
    )
    .await
    .expect("register_once 不应返回 Err");

    assert!(outcome.ok);
    assert_eq!(outcome.code, None);
    assert_eq!(seen.lock().expect("seen 锁中毒").len(), 1);
}

#[tokio::test]
async fn 注册_服务端不可达_返回结构化网络错误() {
    let dir = TempDir::new("auth-register");

    // 127.0.0.1:1 是保留端口，回环上必然拒绝连接。
    // register_once 把网络层失败留在 Err(CtrlError) 里；命令层（auth_register）
    // 负责把它转成 {ok:false, code:"network"}——这里验证的是错误码的稳定性。
    let err = register_once(
        "127.0.0.1:1",
        &dir.path().join("known_hosts.json"),
        "demo_a",
        "pbkdf2$x$y$z",
        "甲",
    )
    .await
    .expect_err("不可达地址应返回 Err(CtrlError)");

    assert_eq!(err.code(), "network", "code 必须是稳定错误码，文案会变");
}
