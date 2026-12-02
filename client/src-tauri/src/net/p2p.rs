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
use peerline_protocol::msg::{Bye, FileChunkHeader, Hello, P2pMsg, FILE_CHUNK};
use peerline_protocol::tls::{
    build_client_config_mtls, build_server_config_mtls, peer_fingerprint, TlsError,
};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch, RwLock};
use tokio::time::timeout;
use tokio_rustls::server::TlsStream;
use tokio_rustls::{TlsAcceptor, TlsConnector};

/// 反查超时（协议 §7.2）。超时即 `identity_timeout` 并断开，不做"先收下再补校验"。
pub const IDENTIFY_TIMEOUT: Duration = Duration::from_secs(2);

/// TLS 握手超时。自签、无链校验，正常是毫秒级。
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// 读完后 `HELLO` 的时间上限。给 10 秒：发起方此刻可能正在等控制通道响应，
/// 卡太紧会把慢机器误判成攻击。
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// 发起方的 TCP 建连超时。与一次性探测（`ctrl`）同值：同机与局域网都在毫秒级。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// 发起方等对端回发 `HELLO` 的上限。
///
/// 对端此刻要做一次指纹反查（最多 2 秒）才放行，给 10 秒是留足排队与慢机器余量。
/// 超时与"被拒"必须能分开：被拒会收到 `BYE`，超时什么也收不到——这两件事
/// 在界面上是两句话。
pub const HELLO_REPLY_TIMEOUT: Duration = Duration::from_secs(10);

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
    /// 本机还没登录，无法声明身份——先拒，比放进来再发现没身份干净。
    pub const LOCAL_NOT_READY: &str = "local_not_ready";
    /// 双端同时发起时的冗余连接（D2）。判负方发这个 reason 后关闭。
    pub const DUPLICATE_CONNECTION: &str = "duplicate_connection";
}

/// 本机在 P2P 握手中要声明出去的身份。
///
/// 登录成功才有：`userId` 来自服务端签发，昵称由用户填。所以监听器先起、身份后填，
/// 用 [`tokio::sync::RwLock`] 槽位共享——未登录时 `None`，闸门直接拒。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfProfile {
    /// 本机 userId。
    pub user_id: String,
    /// 本机昵称。
    pub nickname: String,
}

/// 连接角色。双连去重（D2）的判定依赖它，两端必须对称。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// 我主动连出去的那条。
    Initiator,
    /// 对端连进来、我接下的那条。
    Acceptor,
}

impl Role {
    /// 是否为本端主动发起。
    pub fn is_initiator(self) -> bool {
        matches!(self, Self::Initiator)
    }
}

/// 双连去重的判定：这条连接该不该留下。
///
/// 两端会各自对**同一条连接**调用一次，必须得到相同结论，否则会互删成 0 条
/// 或者各留一条造成重复。规则取 `userId` 字典序：
///
/// ```text
/// keep = (local_id < peer_id) == role.is_initiator()
/// ```
///
/// 验算（A < B，两条连接里只有 A 发起的那条该活）：
/// - A 发起的那条：A 侧 `true == true`、B 侧 `false == false` → 两端都留；
/// - B 发起的那条：A 侧 `true == false`、B 侧 `false == true` → 两端都丢。
///
/// [`dedupe_is_symmetric`] 用例对每一组 id 与角色都验了一遍这个对称性。
pub fn should_keep(local_id: &str, peer_id: &str, role: Role) -> bool {
    (local_id < peer_id) == role.is_initiator()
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

/// 对端端点，等价于 `PEER_ENDPOINT(17)` 的在线分支。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerEndpointInfo {
    /// 对端 IP（服务端按连接源地址填充，不是客户端自报）。
    pub ip: String,
    /// 对端 P2P 监听端口。
    pub port: u16,
    /// 对端证书指纹，用于 TLS pinning。
    pub fingerprint: String,
}

/// 端点查询适配器：`PEER_QUERY(16)` → `PEER_ENDPOINT(17)`。
///
/// 与 [`PeerResolver`] 分开是因为方向相反：一个问"连我的是谁"，一个问"我要连的人在哪个地址"。
/// 合成一个 trait 会让测试替身同时实现两个无关方法，也会让"只读目录不反查"的场景
/// 被迫依赖反查能力。
pub trait PeerDirectory: Send + Sync + 'static {
    /// 查对端端点。`Ok(None)` = 对方不在线（未登录、没上报端点、或不是好友）。
    fn endpoint<'a>(
        &'a self,
        user_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Option<PeerEndpointInfo>, ResolveError>> + Send + 'a>>;
}

/// 发起方建连错误。每个变体对应界面上一句不同的话——统一成"发送失败"会让
/// "对方不在线"和"有人冒充"看起来一样（architecture §6：伪失败比伪成功安全）。
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// 对方不在线或未上报端点。
    #[error("对方不在线")]
    Offline,

    /// 端点查询失败：控制通道不可用。
    #[error("无法查询对端端点：控制通道不可用")]
    DirectoryUnavailable,

    /// 对端证书指纹与目录不符：可能是对方换了证书，也可能是有人在中间。
    #[error("对端证书指纹与目录不一致（对方换了证书，或有人在中间冒充）")]
    FingerprintMismatch,

    /// 对端 `HELLO.userId` 与要连的人不符。
    #[error("对端自称 {actual}，与目标 {expected} 不符")]
    IdentityMismatch { expected: String, actual: String },

    /// 对端明确拒绝（`BYE`）。
    #[error("对端拒绝连接：{0}")]
    Rejected(String),

    /// 网络层失败。
    #[error("网络错误：{0}")]
    Io(#[from] std::io::Error),

    /// 某一步超时。
    #[error("{0} 超时（{1:?}）")]
    Timeout(&'static str, Duration),

    /// 帧或消息编解码失败。
    #[error("协议错误：{0}")]
    Protocol(String),

    /// 本机身份不可用（未登录）。
    #[error("本机尚未登录，无法发起连接")]
    NotReady,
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
///
/// `stream` 用 trait object 而不是具体类型：被动方拿到的是
/// `tokio_rustls::server::TlsStream`，发起方拿到的是 `client::TlsStream`——
/// 两者在 rustls 里是完全不同的类型，但上层只需要"能读写"。用枚举包一层再
/// 到处 match 只会让每个方法都长两遍。
pub struct P2pSession {
    stream: Box<dyn PeerIo>,
    user_id: String,
    fingerprint: String,
    peer_addr: SocketAddr,
    role: Role,
}

/// P2P 双向字节流：`AsyncRead + AsyncWrite` 的组合别名。
///
/// 加 `Unpin` 是必需的：`read_frame` / `write_frame` 的泛型约束要求它，
/// 而 trait object 默认不实现 `Unpin`。
trait PeerIo: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> PeerIo for T {}

impl std::fmt::Debug for P2pSession {
    /// 手写 `Debug`：`TlsStream` 内部的连接状态不适合打印，且私钥相关结构不该进日志。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("P2pSession")
            .field("user_id", &self.user_id)
            .field("fingerprint", &self.fingerprint)
            .field("peer_addr", &self.peer_addr)
            .field("role", &self.role)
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

    /// 这条连接是本端发起还是接下的。双连去重（D2）按它判定。
    pub fn role(&self) -> Role {
        self.role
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

    /// 拆成读、写两半。
    ///
    /// 收发必须能并发：读端会长时间阻塞在"等下一帧"，如果共用一个 `Mutex`，
    /// 发送端永远拿不到锁——表现为"能收不能发"，而且看不出是锁的问题。
    pub fn split(self) -> (P2pReader, P2pWriter) {
        let (read, write) = tokio::io::split(self.stream);
        (
            P2pReader { half: read },
            P2pWriter {
                half: write,
                peer_id: self.user_id,
            },
        )
    }
}

/// 连接读端。
pub struct P2pReader {
    half: tokio::io::ReadHalf<Box<dyn PeerIo>>,
}

/// 读到的一帧：JSON 消息，或文件块（`FILE_CHUNK` 不走 JSON，协议 §4.1）。
#[derive(Debug)]
pub enum P2pInbound {
    /// 普通消息（走 `P2pMsg` 的编解码）。
    Message(P2pMsg),
    /// 文件块：8 字节头 + 裸数据。
    Chunk {
        /// 块归属与序号。
        header: FileChunkHeader,
        /// 块数据（不含 8 字节头）。
        data: Vec<u8>,
    },
}

impl P2pReader {
    /// 读一帧。未知 type 返回 `Ok(None)`（向前兼容）。
    ///
    /// 返回 `Err` 即连接已不可用（对端关闭、网络断、帧非法），调用方应丢弃这条链路。
    pub async fn recv(&mut self) -> Result<Option<P2pInbound>, P2pError> {
        let (header, body) = read_frame(&mut self.half).await?;

        // FILE_CHUNK 必须在消息枚举之前分流：它的负载不是 JSON，
        // 送进 P2pMsg::decode 会失败，而"未知 type 丢弃"会让文件传输
        // 表现为"接收方收不到任何块"——静默丢数据比报错难查得多。
        if header.ty == FILE_CHUNK {
            let (chunk_header, data) = FileChunkHeader::decode(&body)
                .ok_or_else(|| P2pError::Protocol("FILE_CHUNK 负载不足 8 字节头".to_owned()))?;
            return Ok(Some(P2pInbound::Chunk {
                header: chunk_header,
                data: data.to_vec(),
            }));
        }

        P2pMsg::decode(header.ty, &body)
            .map(|msg| msg.map(P2pInbound::Message))
            .map_err(|err| P2pError::Protocol(err.to_string()))
    }
}

/// 连接写端。
pub struct P2pWriter {
    half: tokio::io::WriteHalf<Box<dyn PeerIo>>,
    peer_id: String,
}

impl P2pWriter {
    /// 对端 userId。写端单独持有一份，日志里不用再查池子。
    pub fn peer_id(&self) -> &str {
        &self.peer_id
    }

    /// 写一帧。
    pub async fn send(&mut self, msg: &P2pMsg) -> Result<(), P2pError> {
        write_msg(&mut self.half, msg).await
    }

    /// 写一帧**裸二进制**负载（`FILE_CHUNK(33)` 专用，协议 §4.1）。
    ///
    /// 文件块不走 JSON：`msg::P2pMsg` 的编码器只会产 JSON，而块的负载是
    /// `fileId|seq|data` 拼出的裸字节。这里绕过消息枚举直接写帧，
    /// 头部校验（版本、长度上限）仍走同一套 `Header::validate`，不会放松。
    pub async fn send_raw(&mut self, ty: u8, body: &[u8]) -> Result<(), P2pError> {
        let header = Header::new(ty, body.len() as u32);
        header.validate()?;
        write_frame(&mut self.half, header, body).await?;
        Ok(())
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
    profile: Arc<RwLock<Option<SelfProfile>>>,
}

impl P2pListener {
    /// 绑定临时端口。身份用客户端自己的那张自签证书。
    ///
    /// `profile` 是登录成功后才填的本机身份槽位：闸门放行前要回发 `HELLO`，
    /// 那时必须知道自己的 `userId` 与昵称。未填时新连接一律拒（`local_not_ready`）。
    pub async fn bind(
        identity: Identity,
        profile: Arc<RwLock<Option<SelfProfile>>>,
    ) -> Result<Self, P2pError> {
        let config = build_server_config_mtls(&identity)?;
        let listener = TcpListener::bind(("0.0.0.0", 0)).await?;
        let port = listener.local_addr()?.port();

        Ok(Self {
            listener,
            acceptor: TlsAcceptor::from(Arc::new(config)),
            fingerprint: identity.fingerprint().to_owned(),
            port,
            profile,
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
                            let profile = Arc::clone(&self.profile);

                            tokio::spawn(async move {
                                handle_connection(
                                    stream, peer_addr, acceptor, resolver, profile, events,
                                )
                                .await;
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
    profile: Arc<RwLock<Option<SelfProfile>>>,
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

    match gate(tls, resolver.as_ref(), &profile).await {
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
    profile: &RwLock<Option<SelfProfile>>,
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

    // 第五步：回发自己的 `HELLO`。协议 §7.2 要求双方各发一个——发起方靠它
    // 才能确认"对端真的放行了"，而不是"我发出去没人吭声"。缺了这一步，
    // 发起方只能靠超时判断，而超时无法区分"被拒"和"网络慢"。
    let Some(local) = profile.read().await.clone() else {
        // 还没登录：没有身份可声明。先拒，比放进来再发现没身份干净。
        return Err(reject(&mut tls, reason::LOCAL_NOT_READY, prefix(&fingerprint)).await);
    };

    let echo = P2pMsg::Hello(Hello {
        user_id: local.user_id,
        nickname: local.nickname,
        avatar: None,
        ts: time::OffsetDateTime::now_utc().unix_timestamp(),
        sign: None,
    });

    if write_msg(&mut tls, &echo).await.is_err() {
        return Err(Rejection {
            reason: reason::PROTOCOL_VIOLATION,
            fingerprint_prefix: prefix(&fingerprint),
        });
    }

    Ok(P2pSession {
        stream: Box::new(tls),
        user_id: owner_id,
        fingerprint,
        peer_addr,
        role: Role::Acceptor,
    })
}

/// 主动连接一个好友。
///
/// 流程（协议 §7.1 发起方一侧）：
///
/// ```text
/// PEER_QUERY(16) → 拿 ip/port/指纹
///   → TLS 连接（出示本机证书，pinning 对端指纹）
///   → 发 HELLO
///   → 等对端回发 HELLO（对端闸门放行前发的）
///   → 校验对端自称 == 目标 userId
///   → 双连去重判定
/// ```
///
/// 返回 `Ok(None)` 表示这条连接在去重里判负、已被主动关闭——调用方不该把它当成失败，
/// 另一条（对端发起的那条）会正常到达。
///
/// 端点会过期（对方换网络、重启后端口变化），所以连一次失败会**重查一次**再试。
/// 只重试一次：无限重试会刷爆服务端的查询接口，还会把"对方根本不在线"伪装成"正在连接"。
pub async fn connect_peer(
    directory: &dyn PeerDirectory,
    identity: &Identity,
    local: &SelfProfile,
    peer_id: &str,
) -> Result<Option<P2pSession>, ConnectError> {
    match try_connect(directory, identity, local, peer_id).await {
        Err(err) if is_retryable(&err) => {
            // 第二次查询会拿到最新端点；再失败就是真失败，不再第三次。
            try_connect(directory, identity, local, peer_id).await
        }
        other => other,
    }
}

/// 该错误是否值得"重查端点再来一次"。
///
/// 被拒、指纹不符、身份不符都是**确定性**结论，重试只会重复一次同样的拒绝；
/// 尤其是指纹不符属于安全事件，重试等于反复向中间人证明这里有人在乎。
fn is_retryable(err: &ConnectError) -> bool {
    matches!(
        err,
        ConnectError::Io(_) | ConnectError::Timeout(..) | ConnectError::DirectoryUnavailable
    )
}

/// 一次完整的建连尝试。
async fn try_connect(
    directory: &dyn PeerDirectory,
    identity: &Identity,
    local: &SelfProfile,
    peer_id: &str,
) -> Result<Option<P2pSession>, ConnectError> {
    let endpoint = match directory.endpoint(peer_id).await {
        Ok(Some(endpoint)) => endpoint,
        Ok(None) => return Err(ConnectError::Offline),
        Err(_) => return Err(ConnectError::DirectoryUnavailable),
    };

    // 带本机证书：被动方强制 mTLS，不交证书会在服务端握手阶段被拒，
    // 症状是"连上了立刻被断开"，很容易被当成网络抖动。
    let config = build_client_config_mtls(&endpoint.fingerprint, identity)
        .map_err(|err| ConnectError::Protocol(err.to_string()))?;

    let addr = format!("{}:{}", endpoint.ip, endpoint.port);
    let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect(&addr))
        .await
        .map_err(|_| ConnectError::Timeout("连接", CONNECT_TIMEOUT))??;
    let _ = tcp.set_nodelay(true);

    let connector = TlsConnector::from(Arc::new(config));
    // 只做指纹 pinning，不看主机名：这个 SNI 只为满足 rustls 参数要求。
    let server_name =
        ServerName::try_from("peerline").map_err(|err| ConnectError::Protocol(err.to_string()))?;

    let mut tls = timeout(HANDSHAKE_TIMEOUT, connector.connect(server_name, tcp))
        .await
        .map_err(|_| ConnectError::Timeout("TLS 握手", HANDSHAKE_TIMEOUT))?
        .map_err(|err| classify_connect_handshake(&err))?;

    let hello = P2pMsg::Hello(Hello {
        user_id: local.user_id.clone(),
        nickname: local.nickname.clone(),
        avatar: None,
        ts: time::OffsetDateTime::now_utc().unix_timestamp(),
        sign: None,
    });

    write_msg(&mut tls, &hello)
        .await
        .map_err(|err| ConnectError::Protocol(err.to_string()))?;

    // 等对端的回声。可能是 HELLO（放行），也可能是 BYE（拒绝）。
    let (header, body) = timeout(HELLO_REPLY_TIMEOUT, read_frame(&mut tls))
        .await
        .map_err(|_| ConnectError::Timeout("对端握手应答", HELLO_REPLY_TIMEOUT))??;

    match P2pMsg::decode(header.ty, &body) {
        Ok(Some(P2pMsg::Hello(peer))) => {
            if peer.user_id != peer_id {
                // 证书指纹对得上、但自称是别人：几乎只能发生在客户端被改过的情况。
                let _ = send_bye(&mut tls, reason::IDENTITY_MISMATCH).await;
                return Err(ConnectError::IdentityMismatch {
                    expected: peer_id.to_owned(),
                    actual: peer.user_id,
                });
            }
        }
        Ok(Some(P2pMsg::Bye(bye))) => return Err(ConnectError::Rejected(bye.reason)),
        _ => {
            // 首帧既不是 HELLO 也不是 BYE：对端不符合协议，不猜它的意图。
            return Err(ConnectError::Protocol(format!(
                "对端首帧 type={} 不是 HELLO",
                header.ty
            )));
        }
    }

    // 双连去重：两端几乎同时连会各建一条。判负的这条主动关闭，
    // 保证最终恰好一条存活。判定必须两端对称，见 [`should_keep`]。
    if !should_keep(&local.user_id, peer_id, Role::Initiator) {
        let _ = send_bye(&mut tls, reason::DUPLICATE_CONNECTION).await;
        return Ok(None);
    }

    let peer_addr = tls
        .get_ref()
        .0
        .peer_addr()
        .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)));

    Ok(Some(P2pSession {
        stream: Box::new(tls),
        user_id: peer_id.to_owned(),
        fingerprint: endpoint.fingerprint,
        peer_addr,
        role: Role::Initiator,
    }))
}

/// 发起方握手错误分类：pinning 拒绝要单独报，其余算通用网络失败。
fn classify_connect_handshake(err: &std::io::Error) -> ConnectError {
    if peerline_protocol::tls::is_pinning_rejection(err) {
        return ConnectError::FingerprintMismatch;
    }

    ConnectError::Io(std::io::Error::new(err.kind(), err.to_string()))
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

    /// 只有字典序小的一方发起的那条该活。
    #[test]
    fn only_lexicographically_smaller_side_initiates() {
        assert!(should_keep("alice", "bob", Role::Initiator));
        assert!(!should_keep("bob", "alice", Role::Initiator));
        assert!(should_keep("bob", "alice", Role::Acceptor));
        assert!(!should_keep("alice", "bob", Role::Acceptor));
    }

    /// 去重判定在两端必须对称。
    ///
    /// 同一条连接在一端是 `Initiator`、在另一端是 `Acceptor`，两端各自算一次。
    /// 只要有一组 id 得到不同结论，就会互删成 0 条（都丢）或者各留一条（都留）。
    /// 这条用例把全部组合跑一遍，比"挑两个例子看着对"可靠。
    #[test]
    fn dedupe_is_symmetric() {
        let ids = ["a", "b", "aa", "z", "u_1", "u_10", "user-9"];

        for local in ids {
            for peer in ids {
                if local == peer {
                    // 自己连自己没有合法场景，协议层也不会有这种 userId 对。
                    continue;
                }

                // 连接由 local 发起：local 视角是 Initiator，peer 视角是 Acceptor。
                assert_eq!(
                    should_keep(local, peer, Role::Initiator),
                    should_keep(peer, local, Role::Acceptor),
                    "{local} 发起、{peer} 接受：两端对同一条连接的判定不一致"
                );
            }
        }
    }
}
