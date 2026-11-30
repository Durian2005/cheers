//! 常驻控制通道会话：连接 → 登录 → 心跳保活 → 断线自动重连并重登录。
//!
//! 与一次性探测（[`super::ctrl::ping`]）的分工：本模块管理**有凭据的长生命周期**，
//! 探测只回答"这个地址现在通不通"。两者共用 [`super::ctrl::establish_tls`]，
//! 信任判断（TOFU/pinning）只有一份实现。
//!
//! 状态机（对前端可见的四态，见 [`ConnState`]）：
//!
//! ```text
//! Connecting ──成功──▶ Connected ──断线──▶ Reconnecting ──3s──▶ Connecting
//!     │                    │                                        │
//!     ├─凭据被拒/指纹不符──▶ Offline（终态，不再自动重试）              │
//!     └─网络失败──────────▶ Reconnecting ◀───────────────────────────┘
//! ```
//!
//! 两条**不自动重连**的路径（改动前先想清楚为什么）：
//! 1. **指纹不符是安全事件**：静默循环等于反复向冒充者证明"这里有人在乎这个地址"，
//!    必须停下来让用户决策。
//! 2. **凭据被拒是确定性失败**：错密码重试一百次还是错，只会把服务端的哈希算力
//!    白白烧掉。用户改密码后重新登录即可。
//!
//! 日志纪律：任何地方不得打印 `password_hash` / `token`（AGENTS §11）。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::mpsc;
use tokio::time::timeout;

use peerline_protocol::frame::{read_frame, write_frame, Header};
use peerline_protocol::msg::{ControlMsg, Empty};

use super::ctrl::{establish_tls, CtrlError};
use crate::trust::TrustStore;

/// 断线后的重连间隔（FR-C3：服务端恢复后 ≤10s 恢复在线，固定 3s + 建连耗时足够）。
pub const RECONNECT_INTERVAL: Duration = Duration::from_secs(3);

/// 登录应答超时。服务端要算一次 PBKDF2（约 10ms），留足余量。
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(5);

/// 90s 无任何帧则发 PING（协议 §2.3）。
pub const HEARTBEAT_AFTER: Duration = Duration::from_secs(90);

/// 连续两次 PING 没等到 PONG 判掉线（协议 §2.3）。
pub const MAX_UNANSWERED_PINGS: u32 = 2;

/// 对前端可见的连接状态（状态栏四态，FR-C4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnState {
    /// 未连接（未登录、已登出、或终态失败）。
    Offline,
    /// 正在建立连接（含首次登录）。
    Connecting,
    /// 已连接且已登录。
    Connected,
    /// 断线重连中。
    Reconnecting,
}

/// 会话凭据。`password_hash` 是客户端 PBKDF2 的派生结果（stage1），不是明文。
#[derive(Debug, Clone)]
pub struct Credentials {
    pub username: String,
    pub password_hash: String,
}

/// 会话对外事件。经 `events.rs` 转发为 `域:动作` 命名的 Tauri 事件。
#[derive(Debug, Clone)]
pub enum SessionEvent {
    /// 连接状态变化。
    State(ConnState),
    /// 最近一次登录往返毫秒数（状态栏「已连接 · N ms」）。
    Rtt(u64),
    /// 登录成功。
    LoginOk {
        user_id: String,
        nickname: String,
        avatar: Option<String>,
    },
    /// 服务端拒绝了凭据（1001 等）。终态：停止自动重连。
    LoginRejected { code: u16, message: String },
    /// 对端指纹与记录不符。终态：安全事件，不自动重连。
    TlsMismatch {
        expected: Option<String>,
        actual: Option<String>,
    },
    /// 信任存储本身坏了（文件损坏等）。终态：需要用户修复文件。
    TrustBroken { message: String },
}

/// 用户在界面上的控制命令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionCommand {
    /// 应用主动登出：断开并停止重连循环，回到 Offline。
    Logout,
    /// 应用退出：结束会话任务。
    Shutdown,
}

/// 常驻会话的句柄。命令通道是"尽力送达"：任务终止后发送失败被静默忽略——
/// 调用方此时要么也在退出，要么马上会收到 Offline 事件。
pub struct CtrlSession {
    cmd_tx: mpsc::UnboundedSender<SessionCommand>,
}

impl CtrlSession {
    /// 启动常驻会话任务。凭据是启动的必要条件：没有账号就没有常驻的意义。
    ///
    /// 返回事件接收端；调用方（`events.rs`）负责把它转发给前端，
    /// 测试则直接读它做断言。
    pub fn spawn(
        addr: String,
        trust_path: PathBuf,
        credentials: Credentials,
    ) -> (Self, mpsc::UnboundedReceiver<SessionEvent>) {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();

        tokio::spawn(run(addr, trust_path, credentials, cmd_rx, event_tx));

        (Self { cmd_tx }, event_rx)
    }

    /// 应用主动登出。
    pub fn logout(&self) {
        let _ = self.cmd_tx.send(SessionCommand::Logout);
    }

    /// 应用退出前调用。
    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(SessionCommand::Shutdown);
    }
}

/// 会话任务主循环。状态转移全部经 `event_tx` 对外广播。
async fn run(
    addr: String,
    trust_path: PathBuf,
    credentials: Credentials,
    mut cmd_rx: mpsc::UnboundedReceiver<SessionCommand>,
    events: mpsc::UnboundedSender<SessionEvent>,
) {
    let _ = events.send(SessionEvent::State(ConnState::Connecting));

    loop {
        match connect_and_login(&addr, &trust_path, &credentials).await {
            Attempt::Connected {
                mut stream,
                rtt_ms,
                user_id,
                nickname,
                avatar,
            } => {
                let _ = events.send(SessionEvent::State(ConnState::Connected));
                let _ = events.send(SessionEvent::Rtt(rtt_ms));
                let _ = events.send(SessionEvent::LoginOk {
                    user_id,
                    nickname,
                    avatar,
                });

                match serve(stream.as_mut(), &mut cmd_rx).await {
                    Serve::Logout => {
                        let _ = events.send(SessionEvent::State(ConnState::Offline));
                        return;
                    }
                    Serve::Shutdown => return,
                    Serve::Died => {
                        // 落到下面的重连路径。
                        let _ = events.send(SessionEvent::State(ConnState::Reconnecting));
                    }
                }
            }
            Attempt::TlsMismatch { expected, actual } => {
                // 安全事件：停在这里。静默循环是给冒充者免费送信号。
                let _ = events.send(SessionEvent::TlsMismatch { expected, actual });
                let _ = events.send(SessionEvent::State(ConnState::Offline));
                return;
            }
            Attempt::LoginRejected { code, message } => {
                // 确定性失败：重试只会烧服务端哈希算力，停。
                let _ = events.send(SessionEvent::LoginRejected { code, message });
                let _ = events.send(SessionEvent::State(ConnState::Offline));
                return;
            }
            Attempt::TrustBroken { message } => {
                // 信任文件损坏需要人去修，重试没有任何意义。
                let _ = events.send(SessionEvent::TrustBroken { message });
                let _ = events.send(SessionEvent::State(ConnState::Offline));
                return;
            }
            Attempt::Network(err) => {
                eprintln!("[peerline] 连接失败，{RECONNECT_INTERVAL:?} 后重试：{err}");
                let _ = events.send(SessionEvent::State(ConnState::Reconnecting));
            }
        }

        // 重连等待期也必须响应命令：否则"杀服务端后用户想登出"会卡到永远。
        tokio::select! {
            _ = tokio::time::sleep(RECONNECT_INTERVAL) => {}
            cmd = cmd_rx.recv() => match cmd {
                None | Some(SessionCommand::Shutdown) => return,
                Some(SessionCommand::Logout) => {
                    let _ = events.send(SessionEvent::State(ConnState::Offline));
                    return;
                }
            },
        }

        let _ = events.send(SessionEvent::State(ConnState::Connecting));
    }
}

/// 一次「建连 + 登录」尝试的结果。
enum Attempt {
    Connected {
        // Box：Connected 比其他变体大一个 TLS 流的量级，装箱让 enum 整体保持小尺寸。
        stream: Box<super::ctrl::TlsStream>,
        rtt_ms: u64,
        user_id: String,
        nickname: String,
        avatar: Option<String>,
    },
    TlsMismatch {
        expected: Option<String>,
        actual: Option<String>,
    },
    LoginRejected {
        code: u16,
        message: String,
    },
    TrustBroken {
        message: String,
    },
    /// 网络层失败（超时、拒绝连接、握手失败等）：可重试。
    Network(String),
}

/// 建连并发送 LOGIN，等 LOGIN_OK / LOGIN_ERR。
async fn connect_and_login(addr: &str, trust_path: &PathBuf, credentials: &Credentials) -> Attempt {
    let mut store = match TrustStore::open(trust_path) {
        Ok(store) => store,
        Err(err) => {
            return Attempt::TrustBroken {
                message: err.to_string(),
            }
        }
    };

    let (mut stream, _fingerprint, _decision) = match establish_tls(addr, &mut store).await {
        Ok(ok) => ok,
        Err(CtrlError::Trust(crate::trust::TrustError::Mismatch { expected, actual })) => {
            return Attempt::TlsMismatch {
                expected: Some(expected),
                actual: Some(actual),
            };
        }
        Err(CtrlError::FingerprintMismatch) => {
            // pinning 校验器在握手期就拒绝了：拿不到对端证书，actual 记 None。
            return Attempt::TlsMismatch {
                expected: store.expected(addr).map(str::to_owned),
                actual: None,
            };
        }
        Err(err) => return Attempt::Network(err.to_string()),
    };

    // TOFU 首次连接后把地址→指纹落盘由 establish_tls 内的 decide 完成；
    // 这里只需要登录。
    let login = ControlMsg::Login(peerline_protocol::msg::Login {
        username: credentials.username.clone(),
        password_hash: credentials.password_hash.clone(),
    });
    let body = match login.encode() {
        Ok(body) => body,
        Err(err) => return Attempt::Network(format!("登录帧编码失败：{err}")),
    };

    let started = Instant::now();
    let header = Header::new(login.ty(), body.len() as u32);
    if let Err(err) = timeout(LOGIN_TIMEOUT, write_frame(&mut stream, header, &body)).await {
        return Attempt::Network(format!("登录帧发送失败：{err}"));
    }

    // 服务端要算一次 PBKDF2 才能应答；等到的第一帧应当是 LOGIN_OK / LOGIN_ERR。
    let deadline = Instant::now() + LOGIN_TIMEOUT;
    loop {
        let read = tokio::time::sleep_until(deadline.into());
        tokio::pin!(read);
        tokio::select! {
            _ = &mut read => return Attempt::Network("登录应答超时".to_owned()),
            frame = read_frame(&mut stream) => match frame {
                Ok((header, payload)) => match ControlMsg::decode(header.ty, &payload) {
                    Ok(Some(ControlMsg::LoginOk(ok))) => {
                        return Attempt::Connected {
                            stream: Box::new(stream),
                            rtt_ms: started.elapsed().as_millis() as u64,
                            user_id: ok.user_id,
                            nickname: ok.nickname,
                            avatar: ok.avatar,
                        };
                    }
                    Ok(Some(ControlMsg::LoginErr(err))) => {
                        return Attempt::LoginRejected { code: err.code, message: err.message };
                    }
                    // 其他帧（如插队的 PONG）：丢弃继续等，连接还在。
                    _ => continue,
                },
                Err(err) => return Attempt::Network(format!("登录应答读取失败：{err}")),
            },
        }
    }
}

/// Connected 阶段的去向。
enum Serve {
    /// 用户主动登出。
    Logout,
    /// 应用退出。
    Shutdown,
    /// 连接死亡（IO 错误 / 心跳判死）。
    Died,
}

/// 已连接阶段的读写循环：命令、入站帧、心跳三路 select。
async fn serve(
    stream: &mut super::ctrl::TlsStream,
    cmd_rx: &mut mpsc::UnboundedReceiver<SessionCommand>,
) -> Serve {
    let mut next_check = Instant::now() + HEARTBEAT_AFTER;
    let mut unanswered: u32 = 0;

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => match cmd {
                None | Some(SessionCommand::Shutdown) => return Serve::Shutdown,
                Some(SessionCommand::Logout) => return Serve::Logout,
            },

            frame = read_frame(stream) => match frame {
                Ok((header, payload)) => {
                    // 任何入站帧都证明链路活着：重置心跳计数与计时。
                    next_check = Instant::now() + HEARTBEAT_AFTER;
                    unanswered = 0;
                    // PONG 到了就什么都不用做；其他帧（未知 type / 畸形）按协议 §2.3
                    // 丢弃、保留连接（向前兼容）。M1 没有下行业务帧。
                    if let Ok(Some(ControlMsg::Pong(_))) = ControlMsg::decode(header.ty, &payload) {
                    }
                }
                Err(_) => return Serve::Died,
            },

            _ = tokio::time::sleep_until(next_check.into()) => {
                // 90s 无任何帧 → 发 PING；连续两次无 PONG 判掉线（协议 §2.3）。
                if unanswered >= MAX_UNANSWERED_PINGS {
                    return Serve::Died;
                }

                let ping = ControlMsg::Ping(Empty {});
                match ping.encode() {
                    Ok(body) => {
                        let header = Header::new(ping.ty(), body.len() as u32);
                        if write_frame(stream, header, &body).await.is_err() {
                            return Serve::Died;
                        }
                    }
                    Err(_) => return Serve::Died,
                }
                unanswered += 1;
                // PING 自己不算"收到帧"：下一次检查从现在再等一个完整周期，
                // 否则 PING#1 发出后下一次 select 会立刻到期。
                next_check = Instant::now() + HEARTBEAT_AFTER;
            }
        }
    }
}
