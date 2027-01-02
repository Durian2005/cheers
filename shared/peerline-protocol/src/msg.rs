//! 消息类型与序列化。
//!
//! 与 `docs/protocol.md` §3 / §4 一一对应；改协议的顺序是「先改文档，再改这里」。
//!
//! 帧头里的 `type` 字段决定负载怎么解，所以这里不把类型塞进 JSON（不重复表达），
//! 而是用一个宏把「编号 ↔ 变体 ↔ 负载结构体」绑在一起 —— 三处写错任何一处都编译不过。

use serde::{Deserialize, Serialize};

/// 协议层错误。JSON 解析失败必须变成错误返回，**不能 panic**：
/// 对端一个畸形帧就能让服务端整个进程退出，是 DoS 入口。
#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    /// 负载不是合法 JSON，或字段类型不符。
    #[error("负载解析失败: {0}")]
    Json(#[from] serde_json::Error),
}

/// 解析负载；空负载按 `{}` 处理。
///
/// 协议 §2.1 允许 `body_len = 0` 的纯信号帧（`FRIEND_LIST_REQ` / `PING` / `PONG`）。
/// 对需要字段的消息，`{}` 同样解不出来，错误会照常返回 —— 这里只是让「空对象」与「零字节」
/// 两种写法等价，不放松字段校验。
fn decode_body<T>(body: &[u8]) -> Result<T, ProtocolError>
where
    T: serde::de::DeserializeOwned,
{
    if body.is_empty() {
        if let Ok(value) = serde_json::from_slice(b"{}") {
            return Ok(value);
        }
    }
    Ok(serde_json::from_slice(body)?)
}

/// 空负载。`PING` / `PONG` 这类纯信号帧用它，序列化为 `{}`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Empty {}

/// 好友列表 / 搜索结果里的一条。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendItem {
    pub user_id: String,
    pub nickname: String,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub signature: Option<String>,
    pub online: bool,
}

/// 搜索结果里与当前账号的关系。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    /// 不是好友，可以添加
    None,
    /// 已是好友
    Friend,
    /// 我已申请，等待对方处理
    PendingOut,
    /// 对方申请了我，待我处理
    PendingIn,
}

/// 搜索结果项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchItem {
    pub user_id: String,
    /// 对方账号编号（`202600001` 这种）。
    ///
    /// 昵称可重名、`user_id` 是 ObjectId 乱码，只有编号能让人核对"是不是这个人"。
    /// 老服务端不下发时为 `None`，界面退化成只显示昵称。
    #[serde(default)]
    pub username: Option<String>,
    pub nickname: String,
    #[serde(default)]
    pub avatar: Option<String>,
    pub relation: Relation,
}

// ---------------------------------------------------------------------------
// 控制通道负载（客户端 ↔ 服务端）
// ---------------------------------------------------------------------------

/// 登录请求。`password_hash` 是客户端 PBKDF2 派生的结果，明文口令不出本机。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Login {
    pub username: String,
    pub password_hash: String,
}

/// 登录成功。`token` 用于后续所有控制帧的归属校验。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginOk {
    pub user_id: String,
    /// 自己的账号编号（`202600001` 这种）。
    ///
    /// 编号只在注册那一刻下发过一次，之后客户端一个字节都不持有它；而 `user_id` 是
    /// ObjectId，给用户看等于看乱码。登录是本机唯一已知"我是谁"的时刻，因此回显在这里。
    /// 缺省表示老服务端未下发，界面显示"未同步"，不影响登录本身。
    #[serde(default)]
    pub username: Option<String>,
    pub token: String,
    pub nickname: String,
    #[serde(default)]
    pub avatar: Option<String>,
    /// 个性签名（T4.6 起随登录下发）。
    ///
    /// 加在这里而不是新开一帧 `PROFILE_GET`：登录是本机唯一已知"我是谁"的时刻，
    /// 而设置页要把签名回显出来才知道当前值。缺省表示未设置，老服务端不下发也不会解错。
    #[serde(default)]
    pub signature: Option<String>,
}

/// 登录失败。`code` 见 `docs/protocol.md` §5。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginErr {
    pub code: u16,
    pub message: String,
}

/// 注册请求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Register {
    pub username: String,
    pub password_hash: String,
    pub nickname: String,
}

/// 注册结果。失败时 `code` / `message` 才有值。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterResult {
    pub ok: bool,
    #[serde(default)]
    pub code: Option<u16>,
    #[serde(default)]
    pub message: Option<String>,
}

/// 上报 P2P 监听端点。
///
/// 服务端只是把这份信息转给好友，**不参与连接**；`cert_fingerprint` 让对端能校验
/// TLS 证书归属，是 P2P 身份校验的信任起点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Endpoint {
    pub listen_port: u16,
    #[serde(default)]
    pub lan_ip: Option<String>,
    pub cert_fingerprint: String,
}

/// 好友列表响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendListResp {
    pub items: Vec<FriendItem>,
}

/// 搜索用户请求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendSearch {
    pub keyword: String,
}

/// 搜索用户响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendSearchResult {
    pub items: Vec<SearchItem>,
}

/// 发送好友申请。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendAdd {
    pub to_user_id: String,
    #[serde(default)]
    pub message: String,
}

/// 收到好友申请（服务端推给被申请方）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendReq {
    pub from_user_id: String,
    pub nickname: String,
    #[serde(default)]
    pub message: String,
}

/// 同意好友申请。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendAccept {
    pub from_user_id: String,
}

/// 好友关系已建立（双方都会收到）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendAdded {
    pub friend: FriendItem,
}

/// 待处理申请列表里的一条：谁申请的、验证消息、什么时候。
///
/// `nickname` / `avatar` / `signature` 是服务端在响应时补齐的（`friend_requests` 里只存 id），
/// 目的是让客户端拿到就能直接渲染"新的朋友"列表，不必再按 id 回查资料。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingItem {
    pub from_user_id: String,
    pub nickname: String,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub signature: Option<String>,
    #[serde(default)]
    pub message: String,
    /// 申请创建时间的 Unix 秒。
    pub ts: i64,
}

/// 待处理好友申请列表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendPending {
    pub items: Vec<PendingItem>,
}

/// 好友操作结果（申请 / 同意 / 拒绝三帧共用）。
///
/// 三者语义同构：`ok=false` 时 `code` 必填、`message` 给用户看。
/// 共用同一个结构体是为了让客户端三处处理走同一条路径，
/// 但**不复用 `RegisterResult`** —— 类型名会把"注册结果"的含义带进好友域。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendOpResult {
    pub ok: bool,
    #[serde(default)]
    pub code: Option<u16>,
    #[serde(default)]
    pub message: Option<String>,
}

/// 拒绝一条好友申请（不通知申请方，见 PRD FR-F3）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendReject {
    pub from_user_id: String,
}

/// 好友资料变更（type 66）。
///
/// 好友改了昵称 / 签名 / 头像后，服务端只推给**在线好友**；离线好友靠下次 `FRIEND_LIST` 拿新值。
/// 不为离线用户存"待推送" —— 那等于又造一个离线队列，与 ADR-009 的口径冲突。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendProfile {
    /// 改了资料的那个好友。
    pub user_id: String,
    pub nickname: String,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub signature: Option<String>,
}

/// 在线状态变化。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Presence {
    pub user_id: String,
    pub online: bool,
}

/// 查询某好友的直连端点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerQuery {
    pub user_id: String,
}

/// 好友直连端点。`online == false` 时其它字段无意义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerEndpoint {
    pub user_id: String,
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub port: u16,
    pub online: bool,
    #[serde(default)]
    pub cert_fingerprint: Option<String>,
}

/// 反查指纹归属的请求（type 50）。
///
/// P2P 被动方在 TLS 握手后拿得到对端证书指纹——这证明对端确实持有对应私钥——
/// 但不知道这个人是谁。归属只能由服务端目录回答（`docs/protocol.md` §7.2），
/// 所以这一帧只带指纹，**不带任何自称身份**：带上 `userId` 就等于让对端自己报家门。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerIdentifyReq {
    /// 对端证书 DER 的 SHA-256，小写十六进制，与 `ENDPOINT` 上报格式逐字节一致。
    pub cert_fingerprint: String,
}

/// 反查指纹归属的结果（type 51）。
///
/// `user_id` 缺省是**正常结果**，不是错误：指纹查不到、或该用户不是请求者的好友时，
/// 服务端一律返回缺省。被动方按拒绝处理（fail-closed），不要为此新增错误码。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerIdentify {
    /// 指纹归属的 `userId`；`None` 表示无法确认。
    #[serde(default)]
    pub user_id: Option<String>,
}

// ---------------------------------------------------------------------------
// 账号扩展段（type 70–79，资料更新）
// ---------------------------------------------------------------------------

/// 落库后的完整资料（`PROFILE_UPDATED.user`）。
///
/// 独立成类型而不是复用 `FriendItem`：`FriendItem` 带 `online`，那是"此刻在不在线"，
/// 与资料本身无关。把在线状态塞进资料回执，等于让客户端以为可以据此维护在线目录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileUser {
    pub nickname: String,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub signature: Option<String>,
}

/// 更新个人资料（type 70）。
///
/// 三个字段都可选，`None` 表示"这一项不动"。**三项全缺省是客户端 bug**，服务端回 `1007`：
/// 当成 no-op 处理会让"保存按钮点了没反应"变成正常路径，而用户无法区分它和网络故障。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileUpdate {
    #[serde(default)]
    pub nickname: Option<String>,
    #[serde(default)]
    pub signature: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
}

/// 资料更新结果（type 71）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileUpdated {
    pub ok: bool,
    #[serde(default)]
    pub code: Option<u16>,
    #[serde(default)]
    pub message: Option<String>,
    /// 落库后的完整资料；`ok = false` 时缺省。
    #[serde(default)]
    pub user: Option<ProfileUser>,
}

/// 账号编号分配结果（type 73）。
///
/// 注册必须**先取号**：stage1 的盐是 `SHA-256("peerline:" + username)` 的确定性派生
/// （data-model §5），客户端在注册那一刻还没有编号，算不出 stage1。
/// 所以 `ALLOC_ACCOUNT(72)` 拿号 → 本地派生 → 再发 `REGISTER(4)`。
/// 取号不等于注册成功：昵称校验失败或用户关窗，该号作废（跳号），编号只保证唯一不保证连续。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllocAccountOk {
    /// 形如 `202600001`；失败应答为空串，登录时用它当 `username`。
    pub username: String,
    /// 失败原因码（如 `1008` 存储不可用）；成功时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<u16>,
    /// 面向用户的失败说明；成功时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// 修改密码请求（type 74）。
///
/// 两段 stage1 都由客户端派生：盐取自账号编号 `SHA-256("peerline:" + username)`，
/// 编号在改密码前后不变，所以既不需要服务端下发盐，也不需要先重登一次才能改。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangePassword {
    /// 当前密码派生的 stage1，服务端用它验证"确实是本人在改"。
    pub old_stage1: String,
    /// 新密码派生的 stage1，服务端会再套一层第二段哈希后落库。
    pub new_stage1: String,
}

/// 修改密码结果（type 75）。失败时 `code` / `message` 才有值。
///
/// 成功之后该用户的 token 已被服务端撤销，客户端应回登录页用新密码重登——
/// 否则下一条业务帧会被 `1003` 拒绝，看起来像"改完就断了"。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangePasswordResult {
    pub ok: bool,
    #[serde(default)]
    pub code: Option<u16>,
    #[serde(default)]
    pub message: Option<String>,
}

// ---------------------------------------------------------------------------
// P2P 通道负载（客户端 ↔ 客户端）
// ---------------------------------------------------------------------------

/// 建连后的第一个帧：声明自己是谁。
///
/// 注意它只是「声明」。被动方必须拿这里声明的 `user_id` 去和 TLS 证书指纹反查出的身份比对，
/// 否则任何人都能自称是别人（见 `docs/protocol.md` §7 的待决项）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hello {
    pub user_id: String,
    pub nickname: String,
    #[serde(default)]
    pub avatar: Option<String>,
    pub ts: i64,
    #[serde(default)]
    pub sign: Option<String>,
}

/// 文本消息。
///
/// `burn` 与 `reveal_sec` 是阅后即焚的可选字段：老版本客户端不认识它们，靠 `#[serde(default)]`
/// 兼容 —— 反序列化不会因为缺字段失败，只是当作普通消息处理。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Text {
    pub msg_id: String,
    pub ts: i64,
    pub content: String,
    #[serde(default)]
    pub burn: Option<bool>,
    #[serde(default)]
    pub reveal_sec: Option<u8>,
}

/// 送达回执。收到它才把气泡从「发送中」改成「已送达」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ack {
    pub msg_id: String,
    pub ts: i64,
}

/// 正在输入。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Typing {
    pub is_typing: bool,
}

/// 已读回执（protocol §4.5）。
///
/// 接收方打开会话后发出，表示「`msgId` 这条及更早的消息已读」；
/// 只走当前 P2P 直连，不排队、不落服务端。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Read {
    pub msg_id: String,
}

/// 文件提议。闪照图片时 `burn = true`，并带上 AES-256-GCM 的密钥与 nonce 前缀。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileOffer {
    /// 会话内自增的文件编号。二进制块帧头也是 u32，两处必须一致。
    pub file_id: u32,
    pub name: String,
    pub size: u64,
    pub sha256: String,
    pub chunk_size: u32,
    #[serde(default)]
    pub burn: Option<bool>,
    #[serde(default)]
    pub aes_key: Option<String>,
    #[serde(default)]
    pub iv: Option<String>,
}

/// 同意接收。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileAccept {
    pub file_id: u32,
}

/// 拒绝接收。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileReject {
    pub file_id: u32,
    pub reason: String,
}

/// 文件发送完毕，接收方据此校验整体 SHA-256。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDone {
    pub file_id: u32,
    pub sha256: String,
}

/// 文件通道错误。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileError {
    pub file_id: u32,
    pub reason: String,
}

/// 关闭会话前的礼貌帧。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bye {
    pub reason: String,
}

// ---------------------------------------------------------------------------
// 枚举生成
// ---------------------------------------------------------------------------

/// 把「type 编号 / 变体名 / 负载类型」三者绑定，自动生成 `ty()`、`encode()`、`decode()`。
///
/// 手写 31 个 match 分支最容易出的是「编号写错」和「漏了一个」，
/// 而这两种错误编译器帮不上忙 —— 用一处声明生成全部实现就没这个空间。
macro_rules! msg_set {
    ($name:ident, [$(($ty:literal, $doc:literal, $variant:ident, $payload:ty)),* $(,)?]) => {
        /// 协议消息。编号与 `docs/protocol.md` 的表一一对应。
        #[derive(Debug, Clone, PartialEq)]
        pub enum $name {
            $(
                #[doc = $doc]
                $variant($payload),
            )*
        }

        impl $name {
            /// 本枚举覆盖的全部 type 编号（`FILE_CHUNK` 单独走二进制，不在其中）。
            ///
            /// 契约样本测试用它与 `fixtures` 目录的实际类型集合比对：新增消息会自动出现在这里，
            /// 样本没跟上测试就红。
            pub const ALL_TYPES: &'static [u8] = &[$($ty),*];

            /// 该消息在帧头里占用的 `type` 编号。
            pub fn ty(&self) -> u8 {
                match self {
                    $(Self::$variant(_) => $ty,)*
                }
            }

            /// 序列化为 JSON 负载（不含 8 字节帧头，帧头由 `frame` 模块负责）。
            pub fn encode(&self) -> Result<Vec<u8>, ProtocolError> {
                Ok(match self {
                    $(Self::$variant(payload) => serde_json::to_vec(payload)?,)*
                })
            }

            /// 按 type 反序列化。
            ///
            /// 未知 type 返回 `Ok(None)`：新版本定义的消息到达旧版本时，旧版本应忽略而非断开，
            /// 这是 `docs/protocol.md` §6 的向前兼容契约。
            pub fn decode(ty: u8, body: &[u8]) -> Result<Option<Self>, ProtocolError> {
                Ok(Some(match ty {
                    $($ty => Self::$variant(decode_body(body)?),)*
                    _ => return Ok(None),
                }))
            }
        }
    };
}

msg_set!(
    ControlMsg,
    [
        (1, "登录请求", Login, Login),
        (2, "登录成功", LoginOk, LoginOk),
        (3, "登录失败", LoginErr, LoginErr),
        (4, "注册请求", Register, Register),
        (5, "注册结果", RegisterResult, RegisterResult),
        (6, "上报 P2P 端点", Endpoint, Endpoint),
        (7, "请求好友列表", FriendListReq, Empty),
        (8, "好友列表响应", FriendListResp, FriendListResp),
        (9, "搜索用户", FriendSearch, FriendSearch),
        (10, "搜索结果", FriendSearchResult, FriendSearchResult),
        (11, "发送好友申请", FriendAdd, FriendAdd),
        (12, "收到好友申请", FriendReq, FriendReq),
        (13, "同意好友申请", FriendAccept, FriendAccept),
        (14, "好友关系已建立", FriendAdded, FriendAdded),
        (15, "在线状态变化", Presence, Presence),
        (16, "查询对端端点", PeerQuery, PeerQuery),
        (17, "对端端点响应", PeerEndpoint, PeerEndpoint),
        (18, "心跳", Ping, Empty),
        (19, "心跳应答", Pong, Empty),
        // 50–59：P2P 被动方身份反查（协议 §3.2）。目前只用 50/51，其余留作扩展。
        (50, "反查指纹归属", PeerIdentifyReq, PeerIdentifyReq),
        (51, "指纹归属结果", PeerIdentify, PeerIdentify),
        // 60–69：好友域扩展。1–19 已连续占满，20–49 是 P2P，50–59 已被反查占用。
        (60, "请求待处理申请列表", FriendPendingReq, Empty),
        (61, "待处理申请列表", FriendPending, FriendPending),
        (62, "好友申请结果", FriendAddResult, FriendOpResult),
        (63, "同意申请结果", FriendAcceptResult, FriendOpResult),
        (64, "拒绝好友申请", FriendReject, FriendReject),
        (65, "拒绝申请结果", FriendRejectResult, FriendOpResult),
        (66, "好友资料变更", FriendProfile, FriendProfile),
        // 70–79：账号扩展段。1–19 已满、20–49 是 P2P、50–59 是反查、60–69 是好友域，
        // 资料更新属于账号域，另开一段（协议 §3.3、§6）。
        (70, "更新个人资料", ProfileUpdate, ProfileUpdate),
        (71, "资料更新结果", ProfileUpdated, ProfileUpdated),
        // 72/73 与 70/71 同段：都是账号域、都在未认证/已认证的控制通道上出现。
        (72, "申请账号编号", AllocAccount, Empty),
        (73, "账号编号分配结果", AllocAccountOk, AllocAccountOk),
        // 74/75 同属账号域，但要求已登录（不在守卫白名单里）。
        (74, "修改密码", ChangePassword, ChangePassword),
        (
            75,
            "修改密码结果",
            ChangePasswordResult,
            ChangePasswordResult
        ),
    ]
);

msg_set!(
    P2pMsg,
    [
        (20, "建连后声明身份", Hello, Hello),
        (21, "文本消息", Text, Text),
        (22, "送达回执", Ack, Ack),
        (23, "正在输入", Typing, Typing),
        (24, "已读回执", Read, Read),
        // 25/26 是 P2P 通道自己的心跳（协议 §4.6），与控制通道的 18/19 不是同一对帧：
        // 前者两端直连互探，后者客户端向服务端报到。
        (25, "心跳", Ping, Empty),
        (26, "心跳应答", Pong, Empty),
        (30, "文件提议", FileOffer, FileOffer),
        (31, "同意接收", FileAccept, FileAccept),
        (32, "拒绝接收", FileReject, FileReject),
        (34, "文件传输完成", FileDone, FileDone),
        (35, "文件通道错误", FileError, FileError),
        (39, "关闭会话", Bye, Bye),
    ]
);

// ---------------------------------------------------------------------------
// 二进制块帧（不走 JSON）
// ---------------------------------------------------------------------------

/// `FILE_CHUNK(33)` 的 8 字节二进制头。
///
/// 文件块若 base64 进 JSON，体积膨胀 33%、解析也慢，所以这一种消息的负载是裸字节：
/// `[file_id:u32][seq:u32][data...]`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileChunkHeader {
    /// 与 `FileOffer.file_id` 对应。
    pub file_id: u32,
    /// 块序号，从 0 开始；同时用作闪照分块加密的 nonce 计数。
    pub seq: u32,
}

/// `FILE_CHUNK` 的 type 编号。
pub const FILE_CHUNK: u8 = 33;

impl FileChunkHeader {
    /// 固定长度。
    pub const LEN: usize = 8;

    /// 序列化为 8 字节（大端）。
    pub fn encode(&self) -> [u8; Self::LEN] {
        let mut buf = [0u8; Self::LEN];
        buf[0..4].copy_from_slice(&self.file_id.to_be_bytes());
        buf[4..8].copy_from_slice(&self.seq.to_be_bytes());
        buf
    }

    /// 从负载前 8 字节解析。
    pub fn decode(body: &[u8]) -> Option<(Self, &[u8])> {
        if body.len() < Self::LEN {
            return None;
        }
        let header = Self {
            file_id: u32::from_be_bytes([body[0], body[1], body[2], body[3]]),
            seq: u32::from_be_bytes([body[4], body[5], body[6], body[7]]),
        };
        Some((header, &body[Self::LEN..]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn friend() -> FriendItem {
        FriendItem {
            user_id: "u2".into(),
            nickname: "二号".into(),
            avatar: Some("a3".into()),
            signature: None,
            online: true,
        }
    }

    /// 每种控制消息各一个样本。数量断言放在测试里，防止新增类型时忘了补样本。
    fn control_samples() -> Vec<ControlMsg> {
        vec![
            ControlMsg::Login(Login {
                username: "alice".into(),
                password_hash: "pbkdf2$1$x$y".into(),
            }),
            ControlMsg::LoginOk(LoginOk {
                user_id: "u1".into(),
                username: Some("202600001".into()),
                token: "t".into(),
                nickname: "一号".into(),
                avatar: None,
                signature: None,
            }),
            ControlMsg::LoginErr(LoginErr {
                code: 1001,
                message: "用户名或密码错误".into(),
            }),
            ControlMsg::Register(Register {
                username: "bob".into(),
                password_hash: "h".into(),
                nickname: "三号".into(),
            }),
            ControlMsg::RegisterResult(RegisterResult {
                ok: false,
                code: Some(1002),
                message: Some("用户名已存在".into()),
            }),
            ControlMsg::Endpoint(Endpoint {
                listen_port: 51234,
                lan_ip: Some("192.168.1.5".into()),
                cert_fingerprint: "ab".repeat(32),
            }),
            ControlMsg::FriendListReq(Empty {}),
            ControlMsg::FriendListResp(FriendListResp {
                items: vec![friend()],
            }),
            ControlMsg::FriendSearch(FriendSearch {
                keyword: "bo".into(),
            }),
            ControlMsg::FriendSearchResult(FriendSearchResult {
                items: vec![SearchItem {
                    user_id: "u3".into(),
                    username: Some("202600003".into()),
                    nickname: "四号".into(),
                    avatar: None,
                    relation: Relation::PendingIn,
                }],
            }),
            ControlMsg::FriendAdd(FriendAdd {
                to_user_id: "u2".into(),
                message: "我是隔壁的".into(),
            }),
            ControlMsg::FriendReq(FriendReq {
                from_user_id: "u1".into(),
                nickname: "一号".into(),
                message: String::new(),
            }),
            ControlMsg::FriendAccept(FriendAccept {
                from_user_id: "u1".into(),
            }),
            ControlMsg::FriendAdded(FriendAdded { friend: friend() }),
            ControlMsg::Presence(Presence {
                user_id: "u2".into(),
                online: false,
            }),
            ControlMsg::PeerQuery(PeerQuery {
                user_id: "u2".into(),
            }),
            ControlMsg::PeerEndpoint(PeerEndpoint {
                user_id: "u2".into(),
                ip: "10.0.0.2".into(),
                port: 41000,
                online: true,
                cert_fingerprint: Some("cd".repeat(32)),
            }),
            ControlMsg::Ping(Empty {}),
            ControlMsg::Pong(Empty {}),
            // 50–59：P2P 被动方身份反查
            ControlMsg::PeerIdentifyReq(PeerIdentifyReq {
                cert_fingerprint: "cc".repeat(32),
            }),
            // 缺省 userId 也要能往返：这是"查不到"的正常形态，不是错误
            ControlMsg::PeerIdentify(PeerIdentify { user_id: None }),
            // 60–69：好友域扩展段
            ControlMsg::FriendPendingReq(Empty {}),
            ControlMsg::FriendPending(FriendPending {
                items: vec![PendingItem {
                    from_user_id: "u1".into(),
                    nickname: "一号".into(),
                    avatar: Some("a1".into()),
                    signature: Some("签名".into()),
                    message: "我是隔壁的".into(),
                    ts: 1_700_000_000,
                }],
            }),
            ControlMsg::FriendAddResult(FriendOpResult {
                ok: false,
                code: Some(1005),
                message: Some("已有待处理申请".into()),
            }),
            ControlMsg::FriendAcceptResult(FriendOpResult {
                ok: true,
                code: None,
                message: None,
            }),
            ControlMsg::FriendReject(FriendReject {
                from_user_id: "u1".into(),
            }),
            ControlMsg::FriendRejectResult(FriendOpResult {
                ok: true,
                code: None,
                message: None,
            }),
            ControlMsg::FriendProfile(FriendProfile {
                user_id: "u1".into(),
                nickname: "一号改名了".into(),
                avatar: Some("a3".into()),
                signature: Some("新签名".into()),
            }),
            // 70–79：账号扩展段
            ControlMsg::ProfileUpdate(ProfileUpdate {
                nickname: Some("新昵称".into()),
                signature: None,
                avatar: Some("a4".into()),
            }),
            // 成功与失败两种形态都要往返：失败时 user 必须缺省，
            // 写成必填会把"校验没过"变成解析异常。
            ControlMsg::ProfileUpdated(ProfileUpdated {
                ok: true,
                code: None,
                message: None,
                user: Some(ProfileUser {
                    nickname: "新昵称".into(),
                    avatar: Some("a4".into()),
                    signature: None,
                }),
            }),
            ControlMsg::ProfileUpdated(ProfileUpdated {
                ok: false,
                code: Some(1007),
                message: Some("昵称长度非法".into()),
                user: None,
            }),
            // 取号两帧：请求是空体，应答只有编号。
            ControlMsg::AllocAccount(Empty {}),
            ControlMsg::AllocAccountOk(AllocAccountOk {
                username: "U-2026-0001".into(),
                code: None,
                message: None,
            }),
            // 改密码两帧：请求带新旧两段 stage1，应答是纯结果。
            ControlMsg::ChangePassword(ChangePassword {
                old_stage1: "pbkdf2$100000$b2xkLXNhbHQtMDAwMDAwMQ==$b2xkLWhhc2gtMDAwMDAwMDAwMDAwMDAwMDAwMDAwMQ==".into(),
                new_stage1: "pbkdf2$100000$bmV3LXNhbHQtMDAwMDAwMQ==$bmV3LWhhc2gtMDAwMDAwMDAwMDAwMDAwMDAwMDAwMQ==".into(),
            }),
            ControlMsg::ChangePasswordResult(ChangePasswordResult {
                ok: false,
                code: Some(1001),
                message: Some("旧密码不正确".into()),
            }),
        ]
    }

    /// 每种 P2P 消息各一个样本（`FILE_CHUNK` 是二进制，单独测）。
    fn p2p_samples() -> Vec<P2pMsg> {
        vec![
            P2pMsg::Hello(Hello {
                user_id: "u1".into(),
                nickname: "一号".into(),
                avatar: None,
                ts: 1_700_000_000_000,
                sign: None,
            }),
            P2pMsg::Text(Text {
                msg_id: "m1".into(),
                ts: 1_700_000_000_001,
                content: "在吗".into(),
                burn: Some(true),
                reveal_sec: Some(6),
            }),
            P2pMsg::Ack(Ack {
                msg_id: "m1".into(),
                ts: 1_700_000_000_002,
            }),
            P2pMsg::Typing(Typing { is_typing: true }),
            P2pMsg::Read(Read {
                msg_id: "m1".into(),
            }),
            P2pMsg::Ping(Empty {}),
            P2pMsg::Pong(Empty {}),
            P2pMsg::FileOffer(FileOffer {
                file_id: 7,
                name: "报告.pdf".into(),
                size: 1024,
                sha256: "ef".repeat(32),
                chunk_size: 65536,
                burn: Some(false),
                aes_key: None,
                iv: None,
            }),
            P2pMsg::FileAccept(FileAccept { file_id: 7 }),
            P2pMsg::FileReject(FileReject {
                file_id: 7,
                reason: "空间不足".into(),
            }),
            P2pMsg::FileDone(FileDone {
                file_id: 7,
                sha256: "ef".repeat(32),
            }),
            P2pMsg::FileError(FileError {
                file_id: 7,
                reason: "校验失败".into(),
            }),
            P2pMsg::Bye(Bye {
                reason: "正常关闭".into(),
            }),
        ]
    }

    #[test]
    fn control_roundtrip_all_types() {
        let samples = control_samples();
        // 数量断言：§3 基础段 19 + §3.2 反查 2 + §3.1 好友域扩展 7 + §3.3 账号扩展 6 = 34 种，
        // 少了或多了一个都会暴露。
        assert_eq!(ControlMsg::ALL_TYPES.len(), 34);

        // 同一个 type 允许多份样本（成功/失败、带字段/缺省），所以按 ty 去重后
        // 再与宏生成的类型清单逐个对齐——比"样本条数 == 类型条数"更准确。
        let covered: std::collections::BTreeSet<u8> = samples.iter().map(ControlMsg::ty).collect();
        assert_eq!(covered.len(), ControlMsg::ALL_TYPES.len());
        assert!(
            ControlMsg::ALL_TYPES.iter().all(|ty| covered.contains(ty)),
            "有控制消息类型没有样本"
        );

        for msg in samples {
            let body = msg.encode().unwrap();
            let back = ControlMsg::decode(msg.ty(), &body).unwrap().unwrap();
            assert_eq!(back, msg, "控制消息 type={} 往返失败", msg.ty());
        }
    }

    #[test]
    fn p2p_roundtrip_all_types() {
        let samples = p2p_samples();
        // §4 的 JSON 消息是 13 种（含 25/26 心跳），第 14 种 `FILE_CHUNK` 是二进制帧。
        assert_eq!(samples.len(), 13);
        assert_eq!(samples.len(), P2pMsg::ALL_TYPES.len());
        for msg in samples {
            let body = msg.encode().unwrap();
            let back = P2pMsg::decode(msg.ty(), &body).unwrap().unwrap();
            assert_eq!(back, msg, "P2P 消息 type={} 往返失败", msg.ty());
        }
    }

    #[test]
    fn unknown_type_is_ignored() {
        // 契约：旧版本遇到新版本的消息，应忽略而不是断开连接。
        assert!(ControlMsg::decode(99, b"{}").unwrap().is_none());
        assert!(P2pMsg::decode(200, b"{}").unwrap().is_none());
        // 已分配但未在枚举里的编号（如 27）同样走忽略分支。
        assert!(P2pMsg::decode(27, b"{}").unwrap().is_none());
    }

    #[test]
    fn empty_body_decodes_signal_messages() {
        // 协议 §2.1 允许 body_len = 0：纯信号帧等价于空对象。
        assert_eq!(
            ControlMsg::decode(7, b"").unwrap(),
            Some(ControlMsg::FriendListReq(Empty {}))
        );
        assert_eq!(
            ControlMsg::decode(18, b"").unwrap(),
            Some(ControlMsg::Ping(Empty {}))
        );
        assert_eq!(
            ControlMsg::decode(19, b"").unwrap(),
            Some(ControlMsg::Pong(Empty {}))
        );
        // P2P 心跳同样允许零字节 body（协议 §2.1 / §4.6）。
        assert_eq!(
            P2pMsg::decode(25, b"").unwrap(),
            Some(P2pMsg::Ping(Empty {}))
        );
        assert_eq!(
            P2pMsg::decode(26, b"").unwrap(),
            Some(P2pMsg::Pong(Empty {}))
        );
        // 需要字段的消息不能因为「空」就凭空成功。
        assert!(ControlMsg::decode(1, b"").is_err());
    }

    #[test]
    fn legacy_text_without_burn_fields_parses() {
        // 模拟 M3.5 之前的老客户端发来的 TEXT：没有 burn / revealSec 两个字段。
        let legacy = r#"{"msgId":"m9","ts":1,"content":"老版本"}"#.as_bytes();
        let msg = P2pMsg::decode(21, legacy).unwrap().unwrap();
        match msg {
            P2pMsg::Text(t) => {
                assert_eq!(t.content, "老版本");
                assert_eq!(t.burn, None);
                assert_eq!(t.reveal_sec, None);
            }
            other => panic!("应当是 Text，实际是 {other:?}"),
        }
    }

    #[test]
    fn malformed_json_returns_error_not_panic() {
        // 对端一个畸形帧不能让进程退出（DoS 入口）。
        assert!(ControlMsg::decode(1, b"{not json").is_err());
    }

    #[test]
    fn file_chunk_header_roundtrip() {
        let mut body = FileChunkHeader {
            file_id: 7,
            seq: 42,
        }
        .encode()
        .to_vec();
        body.extend_from_slice(b"payload");

        let (header, data) = FileChunkHeader::decode(&body).unwrap();
        assert_eq!(header.file_id, 7);
        assert_eq!(header.seq, 42);
        assert_eq!(data, b"payload");

        // 不足 8 字节要返回 None，不能越界 panic。
        assert!(FileChunkHeader::decode(&body[..7]).is_none());
    }
}
