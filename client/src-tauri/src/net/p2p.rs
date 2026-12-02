//! P2P 被动方：监听、mTLS 与身份闸门（协议 §7.1–7.3，任务卡 T3.3）。
//!
//! 这一层只干一件事：**确定"连我的是谁"**，然后把一条已通过校验的连接交出去。
//! 业务帧（TEXT / FILE_*）的处理在 T3.5 之后接，这里不解析它们。
//!
//! 闸门顺序严格照 §7.2，任何一步失败都断开，且**在校验完成前不解析任何业务帧**：
//!
//! ```text
//! TLS 握手（mTLS，强制客户端证书）
//!   → 取对端证书指纹
//!   → 读第一帧，必须且只能是 HELLO(20)
//!   → 控制通道反查 PEER_IDENTIFY_REQ(50)
//!   → 与 HELLO.userId 比对
//!   → 放行 / BYE
//! ```
//!
//! 三条拒绝路径各有独立 reason，日志里能分清：`identity_unknown`（查不到或非好友）、
//! `identity_mismatch`（查到了，但不是他自称的那个人）、`identity_timeout`（控制通道
//! 2 秒内没答）。不区分的话，"好友连不上"会变成一团迷雾。
//!
//! # 为什么先读 HELLO 再反查，而不是反查完再读
//!
//! 反查要花钱（一次数据库查询 + 一次控制通道往返）。先读 HELLO 至少能挡掉
//! 连上来什么都不说的连接；更重要的是，`HELLO.userId` 是**比对对象**，
//! 没有它就没有"不一致"这个判据。但注意：它只是断言，不是凭据——
//! 拿它当身份证明等于允许任何人自称是别人。

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use peerline_protocol::frame::{read_frame, write_frame, Header};
use peerline_protocol::identity::Identity;
use peerline_protocol::msg::{Bye, P2pMsg};
use peerline_protocol::tls::{build_server_config_mtls, peer_fingerprint, TlsError};
use tokio::io::AsyncWrite;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;

/// 反查超时（协议 §7.2）。超时即 `identity_timeout` 并断开，不做"先收下再补校验"。
pub const IDENTIFY_TIMEOUT: Duration = Duration::from_secs(2);

/// TLS 握手超时。自签、无链校验，正常是毫秒级。
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// 读完后 `HELLO` 的时间上限。给 10 秒：发起方此刻可能正在等控制通道响应，
/// 卡太紧会把慢机器误判成攻击。
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// `HELLO` 的 type 编号（协议 §4）。
///
/// 闸门要在 `decode` **之前**判断首帧是不是 `HELLO`——先 decode 再判断等于
/// 让业务载荷先进解析器。而没有消息实例也就没有 `.ty()` 可调，只能写成常量。
/// 下面的 `hello_type_matches_protocol` 用例守着它与协议定义不漂移。
const TYPE_HELLO: u8 = 20;

/// 拒绝原因，与协议 §4 的 `BYE.reason` 逐字一致。
pub mod reason {
    /// 指纹查不到归属，或归属者与请求方不是好友（协议要求两者同构）。
    pub const IDENTITY_UNKNOWN: &str = "identity_unknown";
    /// 指纹归属与 `HELLO.userId` 不一致。
    pub const IDENTITY_MISMATCH: &str = "identity_mismatch";
    /// 反查超时。
    pub const IDENTITY_TIMEOUT: &str = "identity_timeout";
    /// 首帧不是 `HELLO`（含"握手后一句话不说"）。
    pub const HELLO_REQUIRED: &str = "hello_required";
    /// 帧格式非法 / 对端未出示证书。
    pub const PROTOCOL_VIOLATION: &str = "protocol_violation";
}

/// 反查失败的原因。只有"控制通道不可用"一种：查不到归属不算错误，那是 `Ok(None)`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    /// 控制通道没连上、已断开，或在超时内没有应答。
    #[error("控制通道不可用")]
    Unavailable,
}

/// 反查结果：`Ok(Some(userId))` 命中，`Ok(None)` 无法确认，`Err` 控制通道不可用。
pub type ResolveResult = Result<Option<String>, ResolveError>;

/// 反查适配器。
///
/// 抽成 trait 而不是直接依赖 [`crate::net::ctrl_session::CtrlSession`]：
/// 闸门的行为（放行 / 三种拒绝）必须能在没有服务端、没有数据库的情况下被测到，
/// 否则这些用例要么跑不起来，要么只能靠"看日志对不对"。
pub trait PeerResolver: Send + Sync + 'static {
    /// 反查指纹归属。实现方负责在 [`IDENTIFY_TIMEOUT`] 内返回。
    fn resolve<'a>(
        &'a self,
        fingerprint: &'a str,
    ) -> Pin<Box<dyn Future<Output = ResolveResult> + Send + 'a>>;
}

/// 监听器与事件。
#[derive(Debug)]
pub enum P2pEvent {
    /// 一条连接通过了闸门。
    Ready(Box<P2pSession>),
    /// 一条连接被拒（已发 BYE 并关闭）。
    Rejected {
        /// 拒绝原因，取值见 [`reason`]。
        reason: &'static str,
        /// 对端指纹前 8 位；拿不到则为空串。
        fingerprint_prefix: String,
        /// 对端地址，仅用于日志。
        peer_addr: SocketAddr,
    },
}

/// P2P 层错误。
#[derive(Debug, thiserror::Error)]
pub enum P2pError {
    /// TCP / TLS 传输错误。
    #[error("网络错误：{0}")]
    Io(#[from] std::io::Error),

    /// TLS 配置构建失败。
    #[error("TLS 配置失败：{0}")]
    Tls(#[from] TlsError),

    /// 帧或消息编解码失败。
    #[error("协议错误：{0}")]
    Protocol(String),

    /// 握手或首帧在限定时间内没完成。
    #[error("{0} 超时（{1:?}）")]
    Timeout(&'static str, Duration),
}

/// 已通过闸门的 P2P 连接。T3.5 在这上面接文本收发。
pub struct P2pSession {
    stream: TlsStream<TcpStream>,
    user_id: String,
    fingerprint: String,
    peer_addr: SocketAddr,
}

impl std::fmt::Debug for P2pSession {
    /// 手写 `Debug`：`TlsStream` 内部的连接状态不适合打印，且私钥相关结构不该进日志。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("P2pSession")
            .field("user_id", &self.user_id)
            .field("fingerprint", &self.fingerprint)
            .field("peer_addr", &self.peer_addr)
            .finish()
    }
}

impl P2pSession {
    /// 对端 userId（由反查确认，不是 `HELLO` 自称）。
    pub fn user_id(&self) -> &str {
        &self.user_id
    }

    /// 对端证书指纹（64 位小写 hex）。
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// 对端地址。
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
    }

    /// 读一帧。未知 type 返回 `Ok(None)`（向前兼容，协议 §6）。
    pub async fn recv(&mut self) -> Result<Option<P2pMsg>, P2pError> {
        let (header, body) = read_frame(&mut self.stream).await?;
        P2pMsg::decode(header.ty, &body).map_err(|err| P2pError::Protocol(err.to_string()))
    }

    /// 写一帧。
    pub async fn send(&mut self, msg: &P2pMsg) -> Result<(), P2pError> {
        write_msg(&mut self.stream, msg).await
    }

    /// 发 `BYE` 并关闭连接。
    pub async fn close_with(&mut self, reason: &str) -> Result<(), P2pError> {
        send_bye(&mut self.stream, reason).await
    }
}

/// P2P 监听器。
///
/// 端口用 `bind("0.0.0.0:0")` 由系统分配后再上报：固定端口会让同机多实例直接撞车
/// （M2 的 WebView2 目录之争同款问题），而"端口被占"在用户眼里就是"程序打不开"。
pub struct P2pListener {
    listener: TcpListener,
    acceptor: TlsAcceptor,
    fingerprint: String,
    port: u16,
}

impl P2pListener {
    /// 绑定临时端口。身份用客户端自己的那张自签证书。
    pub async fn bind(identity: Identity) -> Result<Self, P2pError> {
        let config = build_server_config_mtls(&identity)?;
        let listener = TcpListener::bind(("0.0.0.0", 0)).await?;
        let port = listener.local_addr()?.port();

        Ok(Self {
            listener,
            acceptor: TlsAcceptor::from(Arc::new(config)),
            fingerprint: identity.fingerprint().to_owned(),
            port,
        })
    }

    /// 实际监听的端口，登录后要上报给服务端。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 本机证书指纹，与 [`Self::port`] 一起上报。
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// 跑 accept 循环，直到 `shutdown` 变化。
    ///
    /// 每条连接单独一个任务：闸门里要等控制通道反查，串行处理会让一个慢连接
    /// 挡住后面所有人。
    pub async fn run(
        self,
        resolver: Arc<dyn PeerResolver>,
        events: mpsc::UnboundedSender<P2pEvent>,
        mut shutdown: watch::Receiver<bool>,
    ) {
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                accepted = self.listener.accept() => {
                    match accepted {
                        Ok((stream, peer_addr)) => {
                            let acceptor = self.acceptor.clone();
                            let resolver = Arc::clone(&resolver);
                            let events = events.clone();

                            tokio::spawn(async move {
                                handle_connection(stream, peer_addr, acceptor, resolver, events).await;
                            });
                        }
                        Err(err) => {
                            // accept 失败通常是 fd 用尽或瞬时错误，不该让整个监听器退出。
                            eprintln!("[peerline] P2P accept 失败：{err}");
                        }
                    }
                }
            }
        }
    }
}

/// 处理一条进来的连接：握手 → 过闸门 → 上报结果。
async fn handle_connection(
    stream: TcpStream,
    peer_addr: SocketAddr,
    acceptor: TlsAcceptor,
    resolver: Arc<dyn PeerResolver>,
    events: mpsc::UnboundedSender<P2pEvent>,
) {
    let tls = match timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
        Ok(Ok(tls)) => tls,
        Ok(Err(err)) => {
            // 握手失败（没带客户端证书、协议不匹配）走不到闸门，也没有可用的 BYE 通道。
            eprintln!("[peerline] P2P 握手失败（{peer_addr}）：{err}");
            return;
        }
        Err(_) => {
            eprintln!("[peerline] P2P 握手超时（{peer_addr}）");
            return;
        }
    };

    match gate(tls, resolver.as_ref()).await {
        Ok(session) => {
            eprintln!(
                "[peerline] P2P 已认证：user={} fp={} addr={}",
                session.user_id(),
                prefix(session.fingerprint()),
                session.peer_addr()
            );
            let _ = events.send(P2pEvent::Ready(Box::new(session)));
        }
        Err(rejected) => {
            eprintln!(
                "[peerline] P2P 拒绝：reason={} fp={} addr={}",
                rejected.reason,
                if rejected.fingerprint_prefix.is_empty() {
                    "-"
                } else {
                    &rejected.fingerprint_prefix
                },
                peer_addr
            );
            let _ = events.send(P2pEvent::Rejected {
                reason: rejected.reason,
                fingerprint_prefix: rejected.fingerprint_prefix,
                peer_addr,
            });
        }
    }
}

/// 闸门拒绝的现场信息。
struct Rejection {
    reason: &'static str,
    fingerprint_prefix: String,
}

/// 身份闸门。成功返回已认证会话；失败时已向对端发过 `BYE`。
async fn gate(
    mut tls: TlsStream<TcpStream>,
    resolver: &dyn PeerResolver,
) -> Result<P2pSession, Rejection> {
    let peer_addr = tls
        .get_ref()
        .0
        .peer_addr()
        .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)));

    // 第一步：从 TLS 会话里取对端证书指纹。mTLS 强制，理论上不会为空；
    // 真为空说明配置被改成了"接受但非必需"，属于必须断开的严重问题。
    let fingerprint = match peer_fingerprint(tls.get_ref().1.peer_certificates()) {
        Some(fp) => fp,
        None => return Err(reject(&mut tls, reason::PROTOCOL_VIOLATION, String::new()).await),
    };

    // 第二步：读首帧。只看 type，不 decode —— 校验完成前不得解析任何业务帧。
    let (header, body) = match timeout(HELLO_TIMEOUT, read_frame(&mut tls)).await {
        Ok(Ok(frame)) => frame,
        Ok(Err(err)) => {
            eprintln!("[peerline] P2P 首帧读取失败（{peer_addr}）：{err}");
            return Err(Rejection {
                reason: reason::HELLO_REQUIRED,
                fingerprint_prefix: prefix(&fingerprint),
            });
        }
        Err(_) => {
            return Err(reject(&mut tls, reason::HELLO_REQUIRED, prefix(&fingerprint)).await);
        }
    };

    if header.ty != TYPE_HELLO {
        // 首帧不是 HELLO：直接断开。这里刻意不 decode，避免把 TEXT 之类的
        // 业务载荷交给任何解析器——那怕解析器本身不落库，也已经是注入面。
        return Err(reject(&mut tls, reason::HELLO_REQUIRED, prefix(&fingerprint)).await);
    }

    let hello = match P2pMsg::decode(header.ty, &body) {
        Ok(Some(P2pMsg::Hello(hello))) => hello,
        _ => {
            return Err(reject(&mut tls, reason::PROTOCOL_VIOLATION, prefix(&fingerprint)).await);
        }
    };

    // 第三步：反查归属。超时即拒，不"先收下再补校验"。
    let resolved = match timeout(IDENTIFY_TIMEOUT, resolver.resolve(&fingerprint)).await {
        Ok(Ok(result)) => result,
        Ok(Err(ResolveError::Unavailable)) => {
            return Err(reject(&mut tls, reason::IDENTITY_TIMEOUT, prefix(&fingerprint)).await)
        }
        Err(_) => {
            return Err(reject(&mut tls, reason::IDENTITY_TIMEOUT, prefix(&fingerprint)).await)
        }
    };

    // 第四步：比对。查不到 与 对不上 是两个不同的现场，必须分开——运维只看日志时，
    // 前者通常意味着"对方没上报端点或不是好友"，后者才是"有人自称是别人"。
    let Some(owner_id) = resolved else {
        return Err(reject(&mut tls, reason::IDENTITY_UNKNOWN, prefix(&fingerprint)).await);
    };

    if owner_id != hello.user_id {
        return Err(reject(&mut tls, reason::IDENTITY_MISMATCH, prefix(&fingerprint)).await);
    }

    Ok(P2pSession {
        stream: tls,
        user_id: owner_id,
        fingerprint,
        peer_addr,
    })
}

/// 发 `BYE` 并组装拒绝信息。写失败不影响判定——连接反正要关。
async fn reject(
    tls: &mut TlsStream<TcpStream>,
    reason: &'static str,
    fingerprint_prefix: String,
) -> Rejection {
    let _ = send_bye(tls, reason).await;
    Rejection {
        reason,
        fingerprint_prefix,
    }
}

/// 写一帧。`P2pMsg::encode` 失败只可能是序列化问题，按协议错误上报。
async fn write_msg<S>(stream: &mut S, msg: &P2pMsg) -> Result<(), P2pError>
where
    S: AsyncWrite + Unpin,
{
    let body = msg
        .encode()
        .map_err(|err| P2pError::Protocol(err.to_string()))?;

    write_frame(stream, Header::new(msg.ty(), body.len() as u32), &body).await?;
    Ok(())
}

/// 尽力发一条 `BYE`。调用方通常在关闭路径上，失败没有补救手段。
async fn send_bye<S>(stream: &mut S, reason_text: &str) -> Result<(), P2pError>
where
    S: AsyncWrite + Unpin,
{
    write_msg(
        stream,
        &P2pMsg::Bye(Bye {
            reason: reason_text.to_owned(),
        }),
    )
    .await
}

/// 指纹前 8 位。全量指纹不落日志（协议 §7.3）。
fn prefix(fingerprint: &str) -> String {
    fingerprint.chars().take(8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerline_protocol::msg::Hello;

    /// 守住 [`TYPE_HELLO`] 与协议定义不漂移。
    ///
    /// 闸门在 decode 之前用常量比对首帧类型，常量写错会让**所有** P2P 连接被拒，
    /// 而现象只是"连不上"——这类错误必须由测试当场抓住，不能靠联调发现。
    #[test]
    fn hello_type_matches_protocol() {
        let hello = P2pMsg::Hello(Hello {
            user_id: "u".to_owned(),
            nickname: "n".to_owned(),
            avatar: None,
            ts: 0,
            sign: None,
        });

        assert_eq!(hello.ty(), TYPE_HELLO);
    }

    /// 日志前缀只取前 8 位，且对短串不 panic。
    #[test]
    fn fingerprint_prefix_is_eight_chars() {
        assert_eq!(prefix("0123456789abcdef"), "01234567");
        assert_eq!(prefix("abc"), "abc");
        assert_eq!(prefix(""), "");
    }
}
