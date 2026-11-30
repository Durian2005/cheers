//! Tauri 命令层：前端能调到的 Rust 能力全部在这里登记。
//!
//! 一条纪律：命令只做「参数校验 → 调下层 → 转成前端友好结构」，
//! 不放业务逻辑。这样 `net` / `trust` 都能被单测直接调用，不必起一个窗口。

use std::path::PathBuf;
use std::sync::Mutex;

use serde::Serialize;
use tauri::State;

use crate::net::ctrl;
use crate::net::ctrl_session::{Credentials, CtrlSession};
use crate::trust::TrustStore;

/// 应用级状态。
///
/// 信任存储是文件，两次首次连接同时写会互相覆盖，因此用一把异步锁串行化。
/// 用 `tokio::sync::Mutex` 而不是 `std` 的：这里要在 `.await` 期间持锁。
pub struct AppState {
    trust_path: PathBuf,
    lock: tokio::sync::Mutex<()>,
    /// 常驻控制通道会话。`std::sync::Mutex` 就够：只在命令边界短暂持有，
    /// 从不在 `.await` 期间持锁（会话任务自己长驻后台，不占这把锁）。
    session: Mutex<Option<CtrlSession>>,
}

impl AppState {
    /// 用给定的信任存储路径构造状态。
    pub fn new(trust_path: PathBuf) -> Self {
        Self {
            trust_path,
            lock: tokio::sync::Mutex::new(()),
            session: Mutex::new(None),
        }
    }
}

/// 探测结果。字段可缺省，前端只需要判断 `ok` 与 `code`。
#[derive(Debug, Clone, Serialize)]
pub struct PingResult {
    /// 是否连上并通过了指纹校验、拿到 PONG。
    pub ok: bool,

    /// 心跳往返毫秒数（不含握手）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u64>,

    /// 对端证书指纹（64 位小写 hex）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,

    /// 本次是否首次记录该地址。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_seen: Option<bool>,

    /// 稳定错误码，前端据此选文案。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,

    /// 面向用户的错误说明。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl PingResult {
    fn failure(code: &'static str, error: impl Into<String>) -> Self {
        Self {
            ok: false,
            rtt_ms: None,
            fingerprint: None,
            first_seen: None,
            code: Some(code),
            error: Some(error.into()),
        }
    }
}

/// 连接服务端并测一次心跳往返。
///
/// 首次连接会把对端指纹记入信任存储；已记录时严格比对，不一致直接失败。
///
/// 返回 `Result` 是 Tauri 的要求（异步命令带引用参数时必须有错误位）；
/// 业务失败仍走 `Ok(PingResult { ok: false, .. })`，让前端拿到结构化字段而不是异常。
#[tauri::command]
pub async fn ping_server(state: State<'_, AppState>, addr: String) -> Result<PingResult, String> {
    let addr = addr.trim().to_owned();
    if addr.is_empty() {
        return Ok(PingResult::failure("invalid_addr", "服务端地址为空"));
    }

    // 同一时刻只允许一条探测走到文件写入，避免两次首次连接互相覆盖信任记录。
    let _guard = state.lock.lock().await;

    let mut store = match TrustStore::open(&state.trust_path) {
        Ok(store) => store,
        // 带上路径：信任记录坏了的时候，用户唯一能做的动作就是去检查这个文件
        Err(err) => {
            return Ok(PingResult::failure(
                "trust_storage",
                format!("{err}（{}）", state.trust_path.display()),
            ))
        }
    };

    Ok(match ctrl::ping(&addr, &mut store).await {
        Ok(report) => PingResult {
            ok: true,
            rtt_ms: Some(report.rtt_ms),
            fingerprint: Some(report.fingerprint),
            first_seen: Some(report.first_seen),
            code: None,
            error: None,
        },
        Err(err) => PingResult::failure(err.code(), err.to_string()),
    })
}

/// 启动常驻会话的结果。前端只需要 `started`；重复启动会被旧会话顶替。
#[derive(Debug, Clone, Serialize)]
pub struct StartResult {
    pub started: bool,
}

/// 启动常驻控制通道：连接 → 登录 → 心跳 → 断线自动重连（`net::ctrl_session`）。
///
/// `password_hash` 是**客户端 PBKDF2 的派生结果**而不是明文（明文不出本机，
/// data-model §5）。T1.5 会把 PBKDF2 收进 `auth.rs`，本卡先接收前端传入的派生串。
#[tauri::command]
pub async fn session_start(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    addr: String,
    username: String,
    password_hash: String,
) -> Result<StartResult, String> {
    let addr = addr.trim().to_owned();
    let username = username.trim().to_owned();
    if addr.is_empty() || username.is_empty() || password_hash.is_empty() {
        return Ok(StartResult { started: false });
    }

    let (session, event_rx) = CtrlSession::spawn(
        addr,
        state.trust_path.clone(),
        Credentials {
            username,
            password_hash,
        },
    );

    // 事件转发只在这里接触 AppHandle：会话核心不依赖 Tauri，测试才能不起窗口。
    crate::events::spawn_forwarder(app, event_rx);

    // 同一时刻只保留一个会话：重复登录 = 顶替旧会话（旧会话收到 Shutdown 后退出，
    // 其事件转发任务随 channel 关闭自然结束）。
    let mut slot = state.session.lock().expect("会话槽位锁中毒");
    if let Some(old) = slot.replace(session) {
        old.shutdown();
    }

    Ok(StartResult { started: true })
}

/// 应用主动登出：断开常驻会话并停止重连循环（协议：登出 = 断开，无 LOGOUT 帧）。
#[tauri::command]
pub async fn session_stop(state: State<'_, AppState>) -> Result<(), String> {
    let mut slot = state.session.lock().expect("会话槽位锁中毒");
    if let Some(session) = slot.take() {
        session.logout();
    }
    Ok(())
}
