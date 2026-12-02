//! 前端事件转发：把会话内部事件翻译成 `域:动作` 命名的 Tauri 事件（AGENTS §4）。
//!
//! 会话核心（`net::ctrl_session`）不依赖 Tauri——事件先走 tokio channel，
//! 这里的转发任务再推给 WebView。这样 Rust 侧测试可以不起窗口直接断言事件流。
//!
//! 事件清单（前端只认名字与载荷，不认内部枚举）：
//!
//! | 事件名 | 载荷 | 何时发 |
//! |---|---|---|
//! | `conn:state` | `offline / connecting / connected / reconnecting` | 每次状态变化 |
//! | `conn:rtt` | `{ rttMs }` | 每次登录往返完成 |
//! | `auth:login_result` | `{ ok, userId?, nickname?, avatar?, code?, message? }` | 登录成功或被拒 |
//! | `auth:tls_mismatch` | `{ expected?, actual? }` | 指纹不符（终态） |
//! | `auth:trust_broken` | `{ message }` | 信任存储损坏（终态） |
//! | `friend:req` | `{ fromUserId, nickname, message }` | 收到好友申请（在线推送） |
//! | `friend:added` | `{ friend: { userId, nickname, avatar?, signature?, online } }` | 好友关系建立（双方各一条） |
//! | `friend:presence` | `{ userId, online }` | 好友上/下线 |

use std::sync::Arc;

use serde_json::json;
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::RwLock;

use crate::net::ctrl_session::{ConnState, SessionEvent};
use crate::net::p2p::SelfProfile;
use crate::net::session::MsgEvent;

/// 启动转发任务。会话任务结束（channel 关闭）后转发任务自然退出。
///
/// `profile` 是 P2P 闸门要用的本机身份槽位：登录成功时写入，登出时清空。
/// 放在这里是因为它是"登录结果"的唯一出口——会话核心不认识 AppState，
/// 而再引一条 channel 只为传 userId 属于自找复杂。
pub fn spawn_forwarder(
    app: AppHandle,
    mut rx: UnboundedReceiver<SessionEvent>,
    profile: Arc<RwLock<Option<SelfProfile>>>,
) {
    tauri::async_runtime::spawn(async move {
        while let Some(event) = rx.recv().await {
            let result = match &event {
                SessionEvent::State(state) => app.emit("conn:state", state),

                SessionEvent::Rtt(rtt_ms) => app.emit("conn:rtt", json!({ "rttMs": rtt_ms })),

                SessionEvent::LoginOk {
                    user_id,
                    nickname,
                    avatar,
                } => {
                    // 先写身份再发事件：前端收到 `auth:login_result` 后可能立刻发起
                    // P2P 连接（比如打开上次的会话），此刻闸门必须已经能声明身份。
                    *profile.write().await = Some(SelfProfile {
                        user_id: user_id.clone(),
                        nickname: nickname.clone(),
                    });

                    app.emit(
                        "auth:login_result",
                        json!({
                            "ok": true,
                            "userId": user_id,
                            "nickname": nickname,
                            "avatar": avatar,
                        }),
                    )
                }

                SessionEvent::LoginRejected { code, message } => app.emit(
                    "auth:login_result",
                    json!({ "ok": false, "code": code, "message": message }),
                ),

                SessionEvent::TlsMismatch { expected, actual } => app.emit(
                    "auth:tls_mismatch",
                    json!({ "expected": expected, "actual": actual }),
                ),

                SessionEvent::TrustBroken { message } => {
                    app.emit("auth:trust_broken", json!({ "message": message }))
                }

                SessionEvent::FriendRequest {
                    from_user_id,
                    nickname,
                    message,
                } => app.emit(
                    "friend:req",
                    json!({
                        "fromUserId": from_user_id,
                        "nickname": nickname,
                        "message": message,
                    }),
                ),

                SessionEvent::FriendAdded { friend } => {
                    app.emit("friend:added", json!({ "friend": friend }))
                }

                SessionEvent::Presence { user_id, online } => app.emit(
                    "friend:presence",
                    json!({
                        "userId": user_id,
                        "online": online,
                    }),
                ),
            };

            // 单个事件推送失败只影响这一次 UI 刷新，不值得中断转发循环。
            if let Err(err) = result {
                eprintln!("[peerline] 事件推送失败：{err}");
            }
        }
    });
}

/// 供日志/调试用：状态的可读名。保持与 `conn:state` 载荷一致的 snake_case。
#[allow(dead_code)]
pub fn state_name(state: &ConnState) -> &'static str {
    match state {
        ConnState::Offline => "offline",
        ConnState::Connecting => "connecting",
        ConnState::Connected => "connected",
        ConnState::Reconnecting => "reconnecting",
    }
}

/// 消息事件转发（T3.5–T3.7）。
///
/// 与 `spawn_forwarder` 分开：那条链路只关心"登录/连接"，这条只关心"消息"。
/// 合成一条会让"登出后要不要继续转发消息"变成需要判断的问题，而答案其实是
/// 不需要判断——消息只在有连接时才产生。
///
/// 事件：
/// - `msg:new` `{ peerId, message: { msgId, convId, direction, content, ts, status } }`
/// - `msg:status` `{ peerId, msgId, status }`
pub fn spawn_msg_forwarder(app: AppHandle, mut rx: UnboundedReceiver<MsgEvent>) {
    tauri::async_runtime::spawn(async move {
        while let Some(event) = rx.recv().await {
            let result = match &event {
                MsgEvent::New { peer_id, message } => {
                    app.emit("msg:new", json!({ "peerId": peer_id, "message": message }))
                }

                MsgEvent::Status {
                    peer_id,
                    msg_id,
                    status,
                } => app.emit(
                    "msg:status",
                    json!({
                        "peerId": peer_id,
                        "msgId": msg_id,
                        "status": status.as_str(),
                    }),
                ),
            };

            if let Err(err) = result {
                eprintln!("[peerline] 消息事件推送失败：{err}");
            }
        }
    });
}
