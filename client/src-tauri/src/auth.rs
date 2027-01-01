//! 注册 / 登录 / 登出命令与凭据管理。
//!
//! 职责边界：
//! - **明文口令只活在这一个模块的函数参数里**：Vue 表单 → 命令参数 → PBKDF2，
//!   派生完立刻只剩 stage1 串。不落盘、不进日志、不进任何事件载荷。
//! - **记住的只有用户名**（FR-A5）：`session.json`，登录页预填用。
//! - 常驻会话在 [`crate::net::ctrl_session`]；这里只负责"把凭据交给谁、什么时候收回来"。
//!
//! 盐与哈希（决策 D5，`docs/data-model.md` §5）：
//! - 盐是**确定性派生**而非随机：`saltA = SHA-256("peerline:" + username)` 前 16 字节。
//!   服务端二次哈希是对 stage1 整串的确定性函数，客户端每次换随机盐则整串变化，
//!   落库值永远对不上——同一 `(username, password)` 必须每次产出同一 stage1。
//! - stage1 = `pbkdf2$<iter>$<盐A b64>$<哈希 b64>`，HMAC-SHA256、10 000 次、32 字节。
//!   base64 用标准编码（带 padding），与 `scripts/init-db.js`、fixtures 同一口径。
//!
//! 日志纪律：本模块任何路径不得打印口令、stage1、token（AGENTS §11）。

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use ring::digest;
use ring::pbkdf2;
use serde::Serialize;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

use peerline_protocol::frame::{read_frame, write_frame, Header};
use peerline_protocol::identity::Identity;
use peerline_protocol::msg::{ChangePassword, ControlMsg, Empty, Register, RegisterResult};
use tokio::io::AsyncWriteExt;

use crate::net::ctrl::{establish_tls, CtrlError};
use crate::net::ctrl_session::LOGIN_TIMEOUT;
use crate::net::ctrl_session::{Credentials, CtrlResolver, CtrlSession, EndpointInfo, Expect};
use crate::net::p2p::{P2pEvent, P2pListener};
use crate::trust::TrustStore;

/// PBKDF2 迭代数（data-model §5；`fixtures` 里的 120000 是示意值，真源是 10 000）。
pub const PBKDF2_ITERATIONS: u32 = 10_000;

/// stage1 派生字节数。
pub const STAGE1_LEN: usize = 32;

/// 确定性盐A 的前缀（D5：`SHA-256("peerline:" + username)` 前 16 字节）。
pub const SALT_PREFIX: &str = "peerline:";

/// 账号编号规则（与服务端 `AccountNumber` 一致，protocol §3.3）：
/// 当前形态是 `<四位年><五位序号>`（`202600001`），改版前的 `U-<四位年>-<四位序号>` 仍在库里。
///
/// 客户端**不生成**编号，只负责识别**旧形态**与大小写归一化：编号是服务端用 `counters` 原子分配的。
/// 新编号是纯数字，没有任何归一化动作可用，所以这里只需要认得出旧形态。
const LEGACY_ACCOUNT_MIN_LEN: usize = 11; // U-2026-0001

/// 密码明文最小长度（本地校验；服务端不校验明文，只认 stage1 格式）。
pub const PASSWORD_MIN: usize = 8;

/// 昵称规则（与服务端一致）：trim 后 1–24 字符。
const NICKNAME_MAX_CHARS: usize = 24;

/// session.json 文件名，与 known_hosts.json 同目录（`%LOCALAPPDATA%\PeerLineData\client\`）。
pub const SESSION_FILE_NAME: &str = "session.json";

/// 命令的统一返回结构：`{ok, code, message, username?}`。
///
/// `code` 稳定、可被前端映射文案，三类取值：
/// - 本地校验失败：`invalid_account` / `invalid_password` / `invalid_nickname`；
/// - 网络与信任层失败：复用 [`CtrlError::code()`]（`network` / `tls_fingerprint_mismatch` …）；
/// - 服务端拒绝：协议错误码的字符串形式（`"1002"` 等，见 protocol.md §5）。
#[derive(Debug, Clone, Serialize)]
pub struct AuthOutcome {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// 注册成功时服务端分配的账号编号。这是用户唯一能用来登录的东西，
    /// 前端必须醒目展示——他说的是"我只设昵称和密码"，那么编号就是他的login名。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

impl AuthOutcome {
    fn ok() -> Self {
        Self {
            ok: true,
            code: None,
            message: None,
            username: None,
        }
    }

    fn ok_with_account(username: String) -> Self {
        Self {
            ok: true,
            code: None,
            message: None,
            username: Some(username),
        }
    }

    fn fail(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            code: Some(code.into()),
            message: Some(message.into()),
            username: None,
        }
    }
}

/// 从确定性前缀派生盐A（前 16 字节）。
///
/// 公开是为了测试与 `scripts/init-db.js` 的常量对拍——复算不需要任何秘密，
/// 这正是确定性派生的意义。
pub fn derive_salt(username: &str) -> [u8; 16] {
    let digest = digest::digest(
        &digest::SHA256,
        format!("{SALT_PREFIX}{username}").as_bytes(),
    );
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&digest.as_ref()[..16]);
    salt
}

/// 计算客户端 stage1：`pbkdf2$<iter>$<盐A b64>$<哈希 b64>`。
///
/// 输入是**口令明文**——这是它最后一次以明文形式存在的地方。
pub fn derive_stage1(username: &str, password: &str) -> String {
    let salt = derive_salt(username);
    let mut out = [0u8; STAGE1_LEN];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(PBKDF2_ITERATIONS).expect("迭代数是编译期常量，不为零"),
        &salt,
        password.as_bytes(),
        &mut out,
    );
    format!(
        "pbkdf2${}${}${}",
        PBKDF2_ITERATIONS,
        B64.encode(salt),
        B64.encode(out)
    )
}

/// 形如 `u-2026-0001` 的账号编号（大小写不敏感）。序号至少 4 位。
///
/// 只用于识别**改版前**的形态：新编号（`202600001`）是纯数字，没有大小写问题，
/// 不需要任何转换。这个判断保留是因为存量账号未迁移时仍要靠它把 `u-` 转成大写。
///
/// 手写字节判断而不引 `regex`：只需要一次形态识别，为它拉一个正则库不划算。
fn looks_like_account(value: &str) -> bool {
    let bytes = value.as_bytes();
    if !value.is_ascii() || bytes.len() < LEGACY_ACCOUNT_MIN_LEN {
        return false;
    }

    (bytes[0] == b'u' || bytes[0] == b'U')
        && bytes[1] == b'-'
        && bytes[6] == b'-'
        && bytes[2..6].iter().all(u8::is_ascii_digit)
        && bytes[7..].iter().all(u8::is_ascii_digit)
}

/// 是否为本服务端分配的编号（落库形态，大写 `U`）。
pub fn is_valid_account_number(value: &str) -> bool {
    value.starts_with('U') && looks_like_account(value)
}

/// 登录前的归一化：**只有编号形态**才转大写。
///
/// 编号体系上线前注册的账号（例如演示账号 `demo_a`）名字里有小写，
/// 一律大写化会让这些历史账号永远登不进去 —— 与服务端 `AccountNumber.Normalize` 同一口径。
pub fn normalize_account(value: &str) -> String {
    let trimmed = value.trim();
    if looks_like_account(trimmed) {
        trimmed.to_uppercase()
    } else {
        trimmed.to_owned()
    }
}

/// 登录的本地校验：账号非空 + 密码 ≥8 位。
/// 返回 `Some(code)` 表示不通过，**不得发起任何网络请求**。
///
/// 不再校验用户名格式：编号由服务端分配，客户端做形态校验只会误伤历史账号；
/// 是否真的存在，由服务端统一回 1001（不区分「不存在」与「密码错」）。
pub fn validate_login(account: &str, password: &str) -> Option<&'static str> {
    if account.trim().is_empty() {
        return Some("invalid_account");
    }
    if password.chars().count() < PASSWORD_MIN {
        return Some("invalid_password");
    }
    None
}

/// 注册的本地校验：密码 ≥8 位 + 昵称 trim 后 1–24 字符。
///
/// **没有账号名这一项**：编号由服务端在注册流程里分配（`ALLOC_ACCOUNT(72)`）。
pub fn validate_registration(password: &str, nickname: &str) -> Option<&'static str> {
    if password.chars().count() < PASSWORD_MIN {
        return Some("invalid_password");
    }
    let trimmed = nickname.trim();
    if trimmed.is_empty() || trimmed.chars().count() > NICKNAME_MAX_CHARS {
        Some("invalid_nickname")
    } else {
        None
    }
}

/// 默认路径：`%LOCALAPPDATA%\PeerLineData\client\session.json`（与信任存储同目录）。
pub fn session_file_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("PeerLineData")
        .join("client")
        .join(SESSION_FILE_NAME)
}

/// 读取记住的用户名。文件不存在、为空、损坏一律返回 `None`：
/// 预填只是便利功能，坏数据不值得让登录页报错，更不值得自动清掉（里面可能有
/// 用户手动编辑过的痕迹）。
pub fn load_last_username(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&text).ok()?;
    let username = parsed.get("username")?.as_str()?;
    if username.is_empty() {
        None
    } else {
        Some(username.to_owned())
    }
}

/// 记住用户名（原子写：临时文件 + 改名，与信任存储同一套写法）。
/// 失败只影响下次预填，调用方不应让登录因此中断。
pub fn save_last_username(path: &Path, username: &str) -> std::io::Result<()> {
    let payload = serde_json::json!({ "version": 1, "username": username }).to_string();

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let tmp = path.with_extension("json.tmp");
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(payload.as_bytes())?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// 一次性注册：建 TLS → 取号 `ALLOC_ACCOUNT` → 本地派生 stage1 → `REGISTER` → 断开。
///
/// 为什么是两步（protocol §3.3）：stage1 的盐是 `SHA-256("peerline:" + username)`，
/// 而编号由服务端分配 —— 没有号就算不出 stage1，所以顺序不能反。
/// 两步走**同一条 TLS 连接**：多握一次手除了慢几十毫秒没有任何好处，也不会让取号更安全。
///
/// 注册不需要常驻连接（成功后客户端转去登录，走常驻会话），所以这是一次性往返。
/// 信任判断与登录共用 [`establish_tls`]——TOFU/pinning 只有这一份实现。
/// 公开（而非 `pub(crate)`）是为了让 `tests/auth.rs` 直接对真 TLS 服务端做端到端断言。
///
/// 明文口令在这里被派生后立刻丢弃：本函数的第二参数是它最后一次以明文形式存在的地方。
pub async fn register_once(
    addr: &str,
    trust_path: &Path,
    password: &str,
    nickname: &str,
) -> Result<AuthOutcome, CtrlError> {
    let mut store = TrustStore::open(trust_path)?;
    let (mut stream, _fingerprint, _decision) = establish_tls(addr, &mut store).await?;

    // ---- 第一步：取号 ----
    let alloc = ControlMsg::AllocAccount(Empty {});
    let body = alloc
        .encode()
        .map_err(|err| CtrlError::Protocol(err.to_string()))?;
    let header = Header::new(alloc.ty(), body.len() as u32);

    timeout(LOGIN_TIMEOUT, write_frame(&mut stream, header, &body))
        .await
        .map_err(|_| CtrlError::Timeout("申请账号编号", LOGIN_TIMEOUT))??;

    let (header, payload) = timeout(LOGIN_TIMEOUT, read_frame(&mut stream))
        .await
        .map_err(|_| CtrlError::Timeout("账号编号应答", LOGIN_TIMEOUT))??;

    let username = match ControlMsg::decode(header.ty, &payload) {
        Ok(Some(ControlMsg::AllocAccountOk(allocated))) => {
            // 存储不可用等失败应答：username 为空串、带 code/message（协议 §3.3）。
            // 绝不能拿空串去派生 stage1，更不能把服务端明确给出的 1008 变成超时误报。
            if allocated.username.is_empty() || allocated.code.is_some() {
                let code = allocated
                    .code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "storage_unavailable".to_owned());
                let message = allocated
                    .message
                    .unwrap_or_else(|| "服务存储暂不可用，请稍后重试".to_owned());
                return Ok(AuthOutcome::fail(code, message));
            }
            allocated.username
        }
        Ok(Some(_)) | Ok(None) => return Err(CtrlError::UnexpectedReply(header.ty)),
        Err(err) => return Err(CtrlError::Protocol(err.to_string())),
    };

    // ---- 第二步：用拿到的编号派生 stage1，再提交注册 ----
    let stage1 = derive_stage1(&username, password);

    let register = ControlMsg::Register(Register {
        username: username.clone(),
        password_hash: stage1,
        nickname: nickname.trim().to_owned(),
    });
    let body = register
        .encode()
        .map_err(|err| CtrlError::Protocol(err.to_string()))?;
    let header = Header::new(register.ty(), body.len() as u32);

    timeout(LOGIN_TIMEOUT, write_frame(&mut stream, header, &body))
        .await
        .map_err(|_| CtrlError::Timeout("发送注册请求", LOGIN_TIMEOUT))??;

    // 服务端要算一次 PBKDF2 验格式，应答超时与登录同口径。
    let (header, payload) = timeout(LOGIN_TIMEOUT, read_frame(&mut stream))
        .await
        .map_err(|_| CtrlError::Timeout("注册应答", LOGIN_TIMEOUT))??;

    let _ = stream.shutdown().await;

    match ControlMsg::decode(header.ty, &payload) {
        // 注册被拒也把编号带回去：号码已经分配了（会跳号），前端至少能告诉用户"这个号没建成"。
        Ok(Some(ControlMsg::RegisterResult(result))) => Ok(auth_outcome(result, username)),
        Ok(Some(_)) | Ok(None) => Err(CtrlError::UnexpectedReply(header.ty)),
        Err(err) => Err(CtrlError::Protocol(err.to_string())),
    }
}

/// 服务端注册结果 → 前端结构。失败时 code 取协议错误码的字符串形式。
///
/// 两条路径都把编号带回：注册失败时号码其实已经分配出去了（会跳号），
/// 前端据此能说清"这个号没建成"，而不是让用户以为号还能用。
fn auth_outcome(result: RegisterResult, username: String) -> AuthOutcome {
    if result.ok {
        AuthOutcome::ok_with_account(username)
    } else {
        let mut outcome = AuthOutcome::fail(
            result
                .code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "register_failed".to_owned()),
            result.message.unwrap_or_else(|| "注册失败".to_owned()),
        );
        outcome.username = Some(username);
        outcome
    }
}

/// 网络层错误 → 前端结构（code 复用 CtrlError 的稳定码）。
fn auth_outcome_from(err: CtrlError) -> AuthOutcome {
    AuthOutcome::fail(err.code(), err.to_string())
}

// ---------------------------------------------------------------------------
// Tauri 命令
// ---------------------------------------------------------------------------

/// 注册新账号：本地校验密码与昵称 → 取号 → 派生 stage1 → 提交 → 返回分配到的编号。
///
/// 本地校验不通过**不发起网络请求**；账号名由服务端分配，命令不再接收 `username`。
#[tauri::command]
pub async fn auth_register(
    state: tauri::State<'_, crate::commands::AppState>,
    addr: String,
    password: String,
    nickname: String,
) -> Result<AuthOutcome, String> {
    let addr = addr.trim().to_owned();

    if let Some(code) = validate_registration(&password, &nickname) {
        return Ok(AuthOutcome::fail(code, local_message(code)));
    }

    // 与 ping_server 一样拿全局锁：TOFU 首连会写信任文件，不能并发互踩。
    let _guard = state.lock.lock().await;

    match register_once(&addr, &state.trust_path, &password, &nickname).await {
        Ok(outcome) => Ok(outcome),
        Err(err) => Ok(auth_outcome_from(err)),
    }
}

/// 登录：派生 stage1 → 启动常驻会话（连接 → LOGIN → 心跳 → 自动重连）→ 记住用户名。
///
/// 返回 `ok: true` 表示**会话已启动**，真正的登录结果由 `auth:login_result`
/// 事件异步到达（凭据被拒时前端会收到 `{ok:false, code:"1001", …}`）。
/// 返回 `ok: false` 是本地校验失败，不会发起任何网络请求。
#[tauri::command]
pub async fn auth_login(
    state: tauri::State<'_, crate::commands::AppState>,
    app: tauri::AppHandle,
    addr: String,
    username: String,
    password: String,
) -> Result<AuthOutcome, String> {
    let addr = addr.trim().to_owned();
    // 归一化：小写 `u-2026-0001` 转大写；`demo_a` 这类历史账号原样保留（见 normalize_account）。
    let username = normalize_account(&username);

    if let Some(code) = validate_login(&username, &password) {
        return Ok(AuthOutcome::fail(code, local_message(code)));
    }

    let stage1 = derive_stage1(&username, &password);

    // 本地库：连不上不是登录失败的理由——历史不可用，但聊天本身照常。
    // `local_store` 自带 2 秒超时与限频重试，这里只是"顺手把库连上"；
    // 没能连上也不算完，后面的读命令会按 10 秒的节奏再试（见 commands.rs）。
    let _ = state.local_store().await;

    // 消息事件通道只交接一次：转发任务常驻，登出也不停（登出只是不再产生事件）。
    if let Some(rx) = state.msg_rx.lock().expect("消息事件槽位锁中毒").take() {
        crate::events::spawn_msg_forwarder(
            app.clone(),
            rx,
            Arc::clone(&state.session),
            Arc::clone(&state.profile),
            state.hub.clone(),
        );
    }

    // 先确保 P2P 监听器在跑：端点要在登录成功后随 ENDPOINT 帧上报，
    // 而端口由系统分配，只有监听器起来才知道。
    let endpoint = ensure_p2p(&state).await;

    // 新会话起来前抹掉上一条的镜像：登录结果要等事件回来才定，
    // 这段窗口里若发生重载，恢复出的会是"上一个账号 + 新连接"的错配。
    forget_session(&state);

    let (session, event_rx) = CtrlSession::spawn_with_endpoint(
        addr,
        state.trust_path.clone(),
        Credentials {
            username: username.clone(),
            password_hash: stage1,
        },
        endpoint,
    );

    // 事件转发只在这里接触 AppHandle：会话核心不依赖 Tauri，测试才能不起窗口。
    // `session` 与 `hub` 传进去是为了好友上线时唤醒离线队列（events.rs 的 Presence 分支）。
    crate::events::spawn_forwarder(
        app,
        event_rx,
        Arc::clone(&state.profile),
        Arc::clone(&state.session),
        state.hub.clone(),
        Arc::clone(&state.mirror),
    );

    // 同一时刻只保留一个会话：重复登录 = 顶替旧会话。
    let mut slot = state.session.lock().expect("会话槽位锁中毒");
    if let Some(old) = slot.replace(session) {
        old.shutdown();
    }

    // 记住用户名（FR-A5）。语义是「最近一次登录尝试的用户名」：凭据被拒时
    // 预填的正是用户刚输的那个名字，符合直觉。写失败只影响下次预填，不阻断登录。
    let path = session_file_path();
    if let Err(err) = save_last_username(&path, &username) {
        eprintln!("[cheers] 记住用户名失败（不影响登录）：{err}");
    }

    Ok(AuthOutcome::ok())
}

/// 清空恢复镜像。
///
/// 登出与改密都要调：那之后界面**确实是**未登录，若不清理，用户在这时刷新
/// （或 WebView2 自己恢复一次）就会被 `auth_resume` "恢复"成登录态——
/// 一个已经登出的窗口却显示着主界面，比直接踢回登录页难受得多。
fn forget_session(state: &crate::commands::AppState) {
    *state.mirror.lock().expect("会话镜像锁中毒") = crate::commands::SessionMirror::default();
}

/// 登出：断开常驻会话并停止重连循环（协议：登出 = 断开，无 LOGOUT 帧）。
/// 内存凭据随会话任务终止一并消失；不删 session.json——记住用户名在登出后仍然有效。
#[tauri::command]
pub async fn auth_logout(state: tauri::State<'_, crate::commands::AppState>) -> Result<(), String> {
    // 先清 P2P 身份：登出后不该再用旧账号的身份接别人的连接。
    // 会话句柄也一并收回，闸门反查随之返回"不可用"，新连接一律被拒（协议 §7.3）。
    *state.profile.write().await = None;
    forget_session(&state);

    let mut slot = state.session.lock().expect("会话槽位锁中毒");
    if let Some(session) = slot.take() {
        session.logout();
    }
    Ok(())
}

/// 改密码命令的返回。
///
/// 与 [`AuthOutcome`] 分开：那边是"登录/注册成不成"，这边成功还意味着**登录态已失效**，
/// 前端要据此回登录页，语义不同，混用会诱使调用方把两者当成一回事。
#[derive(Debug, Clone, Serialize)]
pub struct ChangePasswordOutcome {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl ChangePasswordOutcome {
    fn ok() -> Self {
        Self {
            ok: true,
            code: None,
            message: None,
        }
    }

    fn fail(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            code: Some(code.into()),
            message: Some(message.into()),
        }
    }
}

/// 修改密码（`CHANGE_PASSWORD(74)`）。
///
/// 走常驻控制通道而不是一次性 TLS：改密码要求已登录，而 token 只存在于会话任务里。
/// 成功后服务端会撤销该用户的 token，所以这里**主动收掉本地会话与 P2P 身份**——
/// 不主动清理的话，用户的下一次操作会撞上 `1003`，看起来像"改完就坏了"。
#[tauri::command]
pub async fn auth_change_password(
    state: tauri::State<'_, crate::commands::AppState>,
    old_password: String,
    new_password: String,
) -> Result<ChangePasswordOutcome, String> {
    // 本地先挡一遍：密码规则与注册一致，新旧相同直接拒。
    // 服务端也会拒这两种，但那是两次 PBKDF2（各 10 万轮）的往返，没必要。
    if new_password.chars().count() < PASSWORD_MIN {
        return Ok(ChangePasswordOutcome::fail(
            "invalid_password",
            "新密码至少 8 位",
        ));
    }
    if old_password == new_password {
        return Ok(ChangePasswordOutcome::fail(
            "same_password",
            "新密码不能与旧密码相同",
        ));
    }

    // 盐由账号编号派生，所以必须知道登的是哪个账号；session.json 是唯一来源。
    let account = load_last_username(&session_file_path())
        .ok_or_else(|| "尚未登录，无法修改密码".to_owned())?;

    let old_stage1 = derive_stage1(&account, &old_password);
    let new_stage1 = derive_stage1(&account, &new_password);

    let session = crate::commands::session_handle(&state)?;
    let request = ControlMsg::ChangePassword(ChangePassword {
        old_stage1,
        new_stage1,
    });

    let reply = session
        .request(request, Expect::ChangePassword)
        .await
        .map_err(crate::commands::request_error_message)?;

    let result = match reply {
        ControlMsg::ChangePasswordResult(result) => result,
        _ => return Err("服务端应答类型不符".to_owned()),
    };

    if !result.ok {
        return Ok(ChangePasswordOutcome {
            ok: false,
            code: result.code.map(|code| code.to_string()),
            message: result.message,
        });
    }

    // 与 auth_logout 同一套收尾：P2P 身份先清，再收回会话句柄。
    *state.profile.write().await = None;
    forget_session(&state);
    if let Some(session) = state.session.lock().expect("会话槽位锁中毒").take() {
        session.logout();
    }

    Ok(ChangePasswordOutcome::ok())
}

/// 登录页预填用的用户名（FR-A5）。没有记录返回 `None`。
#[tauri::command]
pub async fn auth_last_username() -> Result<Option<String>, String> {
    Ok(load_last_username(&session_file_path()))
}

/// 界面重载后接回仍在运行的会话，返回「是否恢复成功」。
///
/// # 为什么需要这条命令
///
/// 桌面外壳里 WebView2 的原生右键菜单带着「刷新」，F5 也能重载页面，WebView2
/// 崩溃后还会自己重启渲染进程。这些动作只清掉前端状态（Pinia 里那份身份副本），
/// Rust 侧的会话、凭据、P2P 监听、本地库都毫发无损——但界面按初始值渲染就是
/// 登录页，用户看到的是"我明明登着，怎么被踢出来了"，还得重新输一遍口令
/// （而且输错一次才想起来密码是什么）。
///
/// # 为什么是"重放事件"而不是"返回一个结构让前端自己复原"
///
/// 恢复需要的东西不止身份：会话列表、好友列表、设置、待发条数都挂在
/// `auth:login_result` 的监听上。若由前端自己逐个调加载函数，就等于把这些
/// 逻辑抄了第二份，任何一处漏掉都会变成"刷新后消息不显示"这种难以复现的缺陷。
/// 这里按登录时的形状把事件重放一次，各 store 走的完全是同一条路径。
///
/// 镜像为空（未登录、已登出、凭据被拒）时直接返回 `false`，界面留在登录页。
#[tauri::command]
pub async fn auth_resume(
    state: tauri::State<'_, crate::commands::AppState>,
    app: tauri::AppHandle,
) -> Result<bool, String> {
    use tauri::Emitter;

    // 镜像只做一次读：拿到副本后就松锁，后面还要发事件，不该占着它。
    let (me, conn_state, rtt_ms) = {
        let mirror = state.mirror.lock().expect("会话镜像锁中毒");
        (mirror.me.clone(), mirror.state, mirror.rtt_ms)
    };

    let Some(me) = me else {
        return Ok(false);
    };

    // 镜像与句柄双条件。登出/改密先清镜像再收句柄，正常情况下镜像已经空了；
    // 这里再核一次是给"句柄已被别处收走、镜像还没来得及清"的窗口兜底——
    // 把那具已经停了的会话恢复成界面上的"在线"，比不恢复更糟。
    if crate::commands::session_handle(&state).is_err() {
        state.mirror.lock().expect("会话镜像锁中毒").me = None;
        return Ok(false);
    }

    // 顺序照登录时来：连接态 → 往返 → 身份。状态栏先立住，
    // 再让各 store 按 `auth:login_result` 各拉各的数据。
    let _ = app.emit("conn:state", conn_state);
    if let Some(rtt_ms) = rtt_ms {
        let _ = app.emit("conn:rtt", serde_json::json!({ "rttMs": rtt_ms }));
    }
    let _ = app.emit(
        "auth:login_result",
        serde_json::json!({
            "ok": true,
            "userId": me.user_id,
            "username": me.username,
            "nickname": me.nickname,
            "avatar": me.avatar,
            "signature": me.signature,
        }),
    );

    Ok(true)
}

/// 确保 P2P 监听器已启动，返回要上报的端点。
///
/// 重复登录复用同一个监听器：端口与指纹不变，重启反而会让已经拿到端点的人连不上。
///
/// 起不来**不是**致命错误，返回 `None` 让登录继续：这个客户端仍能登录、加好友、
/// 看到谁在线，只是别人连不上它（对端看到的是"不在线"）。身份目录不可写、
/// 端口被防火墙吃掉都会走到这条路径——为它们挡住整个登录，损失远大于收益。
async fn ensure_p2p(state: &crate::commands::AppState) -> Option<EndpointInfo> {
    let mut slot = state.p2p.lock().await;

    if let Some(handle) = slot.as_ref() {
        return Some(EndpointInfo {
            port: handle.port,
            fingerprint: handle.fingerprint.clone(),
        });
    }

    let identity = match Identity::load_or_create(crate::config::identity_dir()) {
        Ok(identity) => identity,
        Err(err) => {
            eprintln!("[cheers] P2P 身份不可用，跳过监听：{err}");
            return None;
        }
    };

    let listener = match P2pListener::bind(identity, Arc::clone(&state.profile)).await {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("[cheers] P2P 监听器启动失败：{err}");
            return None;
        }
    };

    let port = listener.port();
    let fingerprint = listener.fingerprint().to_owned();

    let (shutdown, shutdown_rx) = watch::channel(false);
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();

    tokio::spawn(listener.run(
        Arc::new(CtrlResolver::new(Arc::clone(&state.session))),
        events_tx,
        shutdown_rx,
    ));

    // 被动方接到的连接也交给会话中心：拆读写、起读循环、补发离线队列
    // （T3.5–T3.7 的行为对"我连出去"和"别人连进来"是同一条路径）。
    let hub = state.hub.clone();
    tokio::spawn(async move {
        while let Some(event) = events_rx.recv().await {
            match event {
                P2pEvent::Ready(session) => {
                    let peer_id = session.user_id().to_owned();
                    let role = session.role();
                    eprintln!("[cheers] P2P 已就绪：user={peer_id} role={role:?}");
                    hub.attach(*session).await;
                }
                P2pEvent::Rejected {
                    reason, peer_addr, ..
                } => {
                    eprintln!("[cheers] P2P 被拒：{reason}（{peer_addr}）");
                }
            }
        }
    });

    *slot = Some(crate::commands::P2pHandle {
        port,
        fingerprint: fingerprint.clone(),
        shutdown,
    });

    Some(EndpointInfo { port, fingerprint })
}

/// 本地校验码的默认文案。前端按 code 自己映射，这里只是兜底。
fn local_message(code: &str) -> &'static str {
    match code {
        "invalid_account" => "请输入服务端分配的账号编号",
        "invalid_password" => "密码至少 8 位",
        "invalid_nickname" => "昵称需为 1–24 个字符",
        _ => "输入格式不正确",
    }
}
