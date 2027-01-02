using System.Text.Json.Serialization;

namespace Peerline.Server.Protocol;

/// <summary>
/// 协议消息的统一约束：能自报帧头 <c>type</c>，编解码器据此分派。
/// </summary>
/// <remarks>
/// 之所以让每条消息自己带 <see cref="Type"/>，是因为帧头发出去的编号与负载类型必须来自同一处定义。
/// 若由编解码器另写一张映射表，新增消息时就有「表改了、类型忘了」的空间。
/// </remarks>
public interface IMessage
{
    /// <summary>该消息在帧头里占用的 type 编号。</summary>
    [JsonIgnore]
    MessageType Type { get; }
}

// ---------------------------------------------------------------------------
// 共享结构（作为其它消息的字段出现，本身不是独立消息）
// ---------------------------------------------------------------------------

/// <summary>好友列表 / 好友关系事件里的一条。</summary>
/// <param name="UserId">账号唯一标识，客户端本地历史按它关联。</param>
/// <param name="Nickname">显示名，可被用户随时修改，因此不作主键。</param>
/// <param name="Online">当前是否在线。</param>
/// <param name="Avatar">头像地址或内置编号，未设置时为 <c>null</c>。</param>
/// <param name="Signature">个性签名，未设置时为 <c>null</c>。</param>
public sealed record FriendItem(
    [property: JsonPropertyName("userId")] string UserId,
    [property: JsonPropertyName("nickname")] string Nickname,
    [property: JsonPropertyName("online")] bool Online,
    [property: JsonPropertyName("avatar")] string? Avatar = null,
    [property: JsonPropertyName("signature")] string? Signature = null);

/// <summary>搜索结果里当前账号与目标账号的关系。</summary>
public enum Relation
{
    /// <summary>不是好友，可以申请。</summary>
    None,

    /// <summary>已经是好友。</summary>
    Friend,

    /// <summary>我已申请，等待对方处理。</summary>
    PendingOut,

    /// <summary>对方申请了我，待我处理。</summary>
    PendingIn,
}

/// <summary>搜索结果项。</summary>
/// <param name="Username">对方账号编号（<c>202600001</c> 这种）。昵称可重名、<c>UserId</c> 是 ObjectId，
/// 只有编号能让人核对"是不是这个人"；老客户端不读它。</param>
public sealed record SearchItem(
    [property: JsonPropertyName("userId")] string UserId,
    [property: JsonPropertyName("nickname")] string Nickname,
    [property: JsonPropertyName("relation")] Relation Relation,
    [property: JsonPropertyName("avatar")] string? Avatar = null,
    [property: JsonPropertyName("username")] string? Username = null);

// ---------------------------------------------------------------------------
// 控制通道（客户端 ↔ 服务端，type 1–19）
// ---------------------------------------------------------------------------

/// <summary>登录请求。口令只以 PBKDF2 派生结果传输，明文不出本机。</summary>
public sealed record Login(
    [property: JsonPropertyName("username")] string Username,
    [property: JsonPropertyName("passwordHash")] string PasswordHash) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.Login;
}

/// <summary>登录成功。<c>token</c> 用于后续所有控制帧的归属校验。</summary>
/// <remarks>
/// <c>signature</c> 随登录一并下发（T4.6）：设置页要把签名回显成当前值，
/// 否则用户看不到自己写过什么，一保存就把签名覆盖成空串。
/// 加在这条帧而不是新开 <c>PROFILE_GET</c>：登录是本机唯一已知"我是谁"的时刻，
/// 为一格回显加一帧不划算。缺省为 <c>null</c>（未设置）。
/// </remarks>
public sealed record LoginOk(
    [property: JsonPropertyName("userId")] string UserId,
    [property: JsonPropertyName("token")] string Token,
    [property: JsonPropertyName("nickname")] string Nickname,
    [property: JsonPropertyName("avatar")] string? Avatar = null,
    [property: JsonPropertyName("signature")] string? Signature = null,
    // 自己的账号编号。编号只在注册那一刻下发过一次，之后客户端一个字节都不持有它，
    // 而 userId 是 ObjectId（用户看等于看乱码）——不回显这一格，用户就永远看不到自己的号。
    [property: JsonPropertyName("username")] string? Username = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.LoginOk;
}

/// <summary>登录失败。错误码见 <c>docs/protocol.md</c> §5。</summary>
public sealed record LoginErr(
    [property: JsonPropertyName("code")] ushort Code,
    [property: JsonPropertyName("message")] string Message) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.LoginErr;
}

/// <summary>注册请求。</summary>
public sealed record Register(
    [property: JsonPropertyName("username")] string Username,
    [property: JsonPropertyName("passwordHash")] string PasswordHash,
    [property: JsonPropertyName("nickname")] string Nickname) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.Register;
}

/// <summary>注册结果。成功时 <paramref name="Code"/> / <paramref name="Message"/> 通常为 <c>null</c>。</summary>
public sealed record RegisterResult(
    [property: JsonPropertyName("ok")] bool Ok,
    [property: JsonPropertyName("code")] ushort? Code = null,
    [property: JsonPropertyName("message")] string? Message = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.RegisterResult;
}

/// <summary>上报 P2P 监听端点与证书指纹。</summary>
/// <remarks>
/// 服务端只是把这份信息转给好友，不参与连接；<paramref name="CertFingerprint"/> 是对端校验
/// TLS 证书归属的信任起点（DER 的 SHA-256、小写 hex、64 字符）。
/// </remarks>
public sealed record Endpoint(
    [property: JsonPropertyName("listenPort")] ushort ListenPort,
    [property: JsonPropertyName("certFingerprint")] string CertFingerprint,
    [property: JsonPropertyName("lanIp")] string? LanIp = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.Endpoint;
}

/// <summary>请求好友列表，无负载。</summary>
public sealed record FriendListReq : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendListReq;
}

/// <summary>好友列表响应。</summary>
public sealed record FriendList(
    [property: JsonPropertyName("items")] FriendItem[] Items) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendList;
}

/// <summary>按关键字搜索用户。</summary>
public sealed record FriendSearch(
    [property: JsonPropertyName("keyword")] string Keyword) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendSearch;
}

/// <summary>搜索结果。是否已是好友由每项的 <see cref="Relation"/> 表达。</summary>
public sealed record FriendSearchResult(
    [property: JsonPropertyName("items")] SearchItem[] Items) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendSearchResult;
}

/// <summary>发送好友申请。<paramref name="Message"/> 是附言，允许为空串。</summary>
public sealed record FriendAdd(
    [property: JsonPropertyName("toUserId")] string ToUserId,
    [property: JsonPropertyName("message")] string Message = "") : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendAdd;
}

/// <summary>服务端推给被申请方的申请通知。</summary>
public sealed record FriendReq(
    [property: JsonPropertyName("fromUserId")] string FromUserId,
    [property: JsonPropertyName("nickname")] string Nickname,
    [property: JsonPropertyName("message")] string Message = "") : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendReq;
}

/// <summary>同意好友申请。</summary>
public sealed record FriendAccept(
    [property: JsonPropertyName("fromUserId")] string FromUserId) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendAccept;
}

/// <summary>好友关系已建立（双方都会收到）。</summary>
public sealed record FriendAdded(
    [property: JsonPropertyName("friend")] FriendItem Friend) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendAdded;
}

/// <summary>在线状态变化。</summary>
public sealed record Presence(
    [property: JsonPropertyName("userId")] string UserId,
    [property: JsonPropertyName("online")] bool Online) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.Presence;
}

// ---------------------------------------------------------------------------
// 好友域扩展段（type 60–69，协议 §3.1）
// ---------------------------------------------------------------------------

/// <summary>待处理好友申请里的一条。</summary>
/// <param name="FromUserId">申请人账号 id。</param>
/// <param name="Nickname">申请人昵称，由服务端在响应时补齐（申请记录里只存 id）。</param>
/// <param name="Ts">申请创建时间的 Unix 秒。</param>
/// <param name="Avatar">申请人头像，未设置时为 <c>null</c>。</param>
/// <param name="Signature">申请人签名，未设置时为 <c>null</c>。</param>
/// <param name="Message">验证消息，可为空串。</param>
/// <remarks>
/// 昵称/头像/签名不冗余进 <c>friend_requests</c>：申请人随时可能改资料，
/// 列表每次都要显示最新值，所以读的时候才补齐。
/// </remarks>
public sealed record PendingItem(
    [property: JsonPropertyName("fromUserId")] string FromUserId,
    [property: JsonPropertyName("nickname")] string Nickname,
    [property: JsonPropertyName("ts")] long Ts,
    [property: JsonPropertyName("avatar")] string? Avatar = null,
    [property: JsonPropertyName("signature")] string? Signature = null,
    [property: JsonPropertyName("message")] string Message = "")
{
}

/// <summary>待处理好友申请列表（type 61）。</summary>
public sealed record FriendPending(
    [property: JsonPropertyName("items")] IReadOnlyList<PendingItem> Items) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendPending;
}

/// <summary>请求待处理好友申请列表（type 60，空负载）。</summary>
/// <remarks>
/// 与 <see cref="FriendListReq"/>、<see cref="Ping"/> 同类：纯信号帧，负载是空对象。
/// 客户端登录后与收到申请推送时各拉一次，用于离线期间的申请也能补上。
/// </remarks>
public sealed record FriendPendingReq : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendPendingReq;
}

/// <summary>好友申请结果（type 62）。</summary>
/// <param name="Ok">是否受理。</param>
/// <param name="Code">失败原因，取值见协议 §5；<paramref name="Ok"/> 为 <c>true</c> 时无意义。</param>
/// <param name="Message">面向用户的失败说明。</param>
public sealed record FriendAddResult(
    [property: JsonPropertyName("ok")] bool Ok,
    [property: JsonPropertyName("code")] ushort? Code = null,
    [property: JsonPropertyName("message")] string? Message = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendAddResult;
}

/// <summary>同意好友申请的结果（type 63）。</summary>
/// <remarks>
/// 与 <see cref="FriendAddResult"/>、<see cref="FriendRejectResult"/> 字段完全同构。
/// 不抽公共基类：C# record 的位置参数继承会生成同名重复属性，接线语义反而更模糊；
/// 三份只读结构各写一遍，改动时一起改（契约样本会同时红）。
/// </remarks>
public sealed record FriendAcceptResult(
    [property: JsonPropertyName("ok")] bool Ok,
    [property: JsonPropertyName("code")] ushort? Code = null,
    [property: JsonPropertyName("message")] string? Message = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendAcceptResult;
}

/// <summary>拒绝一条好友申请（type 64）。</summary>
/// <param name="FromUserId">被拒绝的申请人 id。</param>
/// <remarks>拒绝不通知申请方（PRD FR-F3），只回执给拒绝方。</remarks>
public sealed record FriendReject(
    [property: JsonPropertyName("fromUserId")] string FromUserId) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendReject;
}

/// <summary>拒绝好友申请的结果（type 65）。</summary>
public sealed record FriendRejectResult(
    [property: JsonPropertyName("ok")] bool Ok,
    [property: JsonPropertyName("code")] ushort? Code = null,
    [property: JsonPropertyName("message")] string? Message = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendRejectResult;
}

/// <summary>好友资料变更推送（type 66）。</summary>
/// <param name="UserId">改了资料的那个好友。</param>
/// <param name="Nickname">新的显示名。</param>
/// <param name="Avatar">新头像，未设置为 <c>null</c>。</param>
/// <param name="Signature">新签名，未设置为 <c>null</c>。</param>
/// <remarks>
/// 只推给**在线好友**：离线好友上线后拉 <c>FRIEND_LIST</c> 自然拿到新值。
/// 服务端不为离线用户存"待推送"，否则就是第二个离线队列（ADR-002 / ADR-009 的同一口径）。
/// </remarks>
public sealed record FriendProfile(
    [property: JsonPropertyName("userId")] string UserId,
    [property: JsonPropertyName("nickname")] string Nickname,
    [property: JsonPropertyName("avatar")] string? Avatar = null,
    [property: JsonPropertyName("signature")] string? Signature = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FriendProfile;
}

// ---------------------------------------------------------------------------
// 账号扩展段（type 70–79，协议 §3.3）
// ---------------------------------------------------------------------------

/// <summary>落库后的完整资料，作为 <see cref="ProfileUpdated.User"/> 回传。</summary>
/// <param name="Nickname">当前昵称。</param>
/// <param name="Avatar">当前头像，未设置为 <c>null</c>。</param>
/// <param name="Signature">当前签名，未设置为 <c>null</c>。</param>
/// <remarks>
/// 不复用 <see cref="FriendItem"/>：后者带 <c>online</c>，那是"此刻在不在线"，
/// 与资料本身无关；混在一起会让客户端以为资料回执能用来维护在线目录。
/// </remarks>
public sealed record ProfileUser(
    [property: JsonPropertyName("nickname")] string Nickname,
    [property: JsonPropertyName("avatar")] string? Avatar = null,
    [property: JsonPropertyName("signature")] string? Signature = null);

/// <summary>更新个人资料（type 70）。三个字段都可选，缺省表示"这一项不动"。</summary>
/// <param name="Nickname">新昵称；<c>null</c> 表示不改。</param>
/// <param name="Signature">新签名；<c>null</c> 表示不改。</param>
/// <param name="Avatar">新头像（内置编号 <c>a1</c>…<c>a12</c>）；<c>null</c> 表示不改。</param>
/// <remarks>
/// **三项全缺省是客户端 bug**，服务端回 1007 而不是当 no-op：
/// 静默成功会让"保存按钮点了没反应"变成正常路径，用户无法与网络故障区分。
/// </remarks>
public sealed record ProfileUpdate(
    [property: JsonPropertyName("nickname")] string? Nickname = null,
    [property: JsonPropertyName("signature")] string? Signature = null,
    [property: JsonPropertyName("avatar")] string? Avatar = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.ProfileUpdate;
}

/// <summary>资料更新结果（type 71）。</summary>
/// <param name="Ok">是否保存成功。</param>
/// <param name="Code">失败原因，取值见协议 §5；成功时为 <c>null</c>。</param>
/// <param name="Message">面向用户的失败说明。</param>
/// <param name="User">落库后的完整资料；失败时为 <c>null</c>。</param>
public sealed record ProfileUpdated(
    [property: JsonPropertyName("ok")] bool Ok,
    [property: JsonPropertyName("code")] ushort? Code = null,
    [property: JsonPropertyName("message")] string? Message = null,
    [property: JsonPropertyName("user")] ProfileUser? User = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.ProfileUpdated;
}

/// <summary>查询某个好友的直连端点。</summary>
public sealed record PeerQuery(
    [property: JsonPropertyName("userId")] string UserId) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.PeerQuery;
}

/// <summary>
/// 好友直连端点。<paramref name="Online"/> 为 <c>false</c> 时其余字段无意义。
/// </summary>
public sealed record PeerEndpoint(
    [property: JsonPropertyName("userId")] string UserId,
    [property: JsonPropertyName("online")] bool Online,
    [property: JsonPropertyName("ip")] string Ip = "",
    [property: JsonPropertyName("port")] ushort Port = 0,
    [property: JsonPropertyName("certFingerprint")] string? CertFingerprint = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.PeerEndpoint;
}

/// <summary>按证书指纹反查归属（type 50）。</summary>
/// <param name="CertFingerprint">对端证书 DER 的 SHA-256，小写十六进制（与 <see cref="Endpoint"/> 上报格式一致）。</param>
/// <remarks>
/// P2P 被动方在握手后只拿到指纹（证明对端确实持有对应私钥），不知道是谁；
/// 归属只能由服务端目录回答（协议 §7.2）。这一帧刻意**不带自称身份**，
/// 因为对端说的 userId 在这个方向上没有任何证明力。
/// </remarks>
public sealed record PeerIdentifyReq(
    [property: JsonPropertyName("certFingerprint")] string CertFingerprint) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.PeerIdentifyReq;
}

/// <summary>指纹归属结果（type 51）。</summary>
/// <param name="UserId">归属的账号 id；<c>null</c> 表示无法确认。</param>
/// <remarks>
/// <c>null</c> 是**正常结果**而不是错误：指纹查不到、或该用户不是请求者的好友时一律返回 null。
/// 被动方遇到 null 按拒绝处理（fail-closed），不要为此新增错误码——否则客户端要多写一条只为
/// "反查失败"服务的分支，收益为零。
/// </remarks>
public sealed record PeerIdentify(
    [property: JsonPropertyName("userId")] string? UserId = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.PeerIdentify;
}

/// <summary>心跳，无负载。</summary>
public sealed record Ping : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.Ping;
}

/// <summary>心跳应答，无负载。</summary>
public sealed record Pong : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.Pong;
}

/// <summary>申请账号编号（type 72），无负载。</summary>
/// <remarks>
/// 注册前必须先取号：stage1 的盐由用户名确定性派生（data-model §5），
/// 客户端在注册那一刻还没有编号，算不出 stage1。取号不等于注册成功——号码可能作废（跳号），
/// 只保证唯一、不保证连续。
/// </remarks>
public sealed record AllocAccount : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.AllocAccount;
}

/// <summary>
/// 账号编号分配结果（type 73）：成功时 <paramref name="Username"/> 形如 <c>202600001</c>；
/// 失败（如存储不可用 <c>1008</c>）时 <paramref name="Username"/> 为空串、<paramref name="Code"/> 非空。
/// </summary>
public sealed record AllocAccountOk(
    [property: JsonPropertyName("username")] string Username,
    [property: JsonPropertyName("code")] ushort? Code = null,
    [property: JsonPropertyName("message")] string? Message = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.AllocAccountOk;
}

/// <summary>修改密码（type 74）：客户端传新旧两段 stage1，服务端验旧、落新。</summary>
/// <remarks>
/// 两段都由客户端派生，盐取自账号编号（<c>SHA-256("peerline:" + username)</c>）：
/// 编号不变则盐不变，所以改密码不需要先重登、也不需要服务端下发盐。
/// </remarks>
public sealed record ChangePassword(
    [property: JsonPropertyName("oldStage1")] string OldStage1,
    [property: JsonPropertyName("newStage1")] string NewStage1) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.ChangePassword;
}

/// <summary>修改密码结果（type 75）。成功后该用户的 token 已作废，需用新密码重登。</summary>
public sealed record ChangePasswordResult(
    [property: JsonPropertyName("ok")] bool Ok,
    [property: JsonPropertyName("code")] ushort? Code = null,
    [property: JsonPropertyName("message")] string? Message = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.ChangePasswordResult;
}

// ---------------------------------------------------------------------------
// P2P 通道（客户端 ↔ 客户端，type 20–49）
// ---------------------------------------------------------------------------

/// <summary>
/// 建连后的第一个帧：声明自己是谁。
/// </summary>
/// <remarks>
/// 它只是「声明」。被动方必须拿这里的 <paramref name="UserId"/> 与 TLS 证书指纹反查出的身份比对，
/// 否则任何人都能自称是别人（<c>docs/protocol.md</c> §7.2）。
/// </remarks>
public sealed record Hello(
    [property: JsonPropertyName("userId")] string UserId,
    [property: JsonPropertyName("nickname")] string Nickname,
    [property: JsonPropertyName("ts")] long Ts,
    [property: JsonPropertyName("avatar")] string? Avatar = null,
    [property: JsonPropertyName("sign")] string? Sign = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.Hello;
}

/// <summary>
/// 文本消息。<paramref name="Burn"/> / <paramref name="RevealSec"/> 是阅后即焚的可选字段：
/// 老版本客户端不认识它们，缺字段时按普通消息处理（<c>docs/protocol.md</c> §8）。
/// </summary>
public sealed record Text(
    [property: JsonPropertyName("msgId")] string MsgId,
    [property: JsonPropertyName("ts")] long Ts,
    [property: JsonPropertyName("content")] string Content,
    [property: JsonPropertyName("burn")] bool? Burn = null,
    [property: JsonPropertyName("revealSec")] byte? RevealSec = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.Text;
}

/// <summary>送达回执。收到它才把气泡从「发送中」改成「已送达」。</summary>
public sealed record Ack(
    [property: JsonPropertyName("msgId")] string MsgId,
    [property: JsonPropertyName("ts")] long Ts) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.Ack;
}

/// <summary>正在输入。</summary>
public sealed record Typing(
    [property: JsonPropertyName("isTyping")] bool IsTyping) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.Typing;
}

/// <summary>已读回执（protocol §4.5）：对方打开会话后回一条，表示到 <see cref="MsgId"/> 为止已读。</summary>
public sealed record Read(
    [property: JsonPropertyName("msgId")] string MsgId) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.Read;
}

/// <summary>P2P 心跳探测（type 25，空负载，协议 §4.6）。</summary>
/// <remarks>
/// 与控制通道的 <see cref="Ping"/> 不是同一条链路上的帧：这一个只走客户端直连，
/// 空闲时探测半开连接用，服务端只保证契约一致、不参与收发。
/// </remarks>
public sealed record P2pPing : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.P2pPing;
}

/// <summary>P2P 心跳应答（type 26，空负载，协议 §4.6）。</summary>
public sealed record P2pPong : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.P2pPong;
}

/// <summary>
/// 文件提议。闪照图片时 <paramref name="Burn"/> 为 <c>true</c>，并带上 AES-256-GCM 的
/// 密钥与 nonce 前缀（<paramref name="AesKey"/> / <paramref name="Iv"/>，均为 Base64）。
/// </summary>
public sealed record FileOffer(
    [property: JsonPropertyName("fileId")] uint FileId,
    [property: JsonPropertyName("name")] string Name,
    [property: JsonPropertyName("size")] ulong Size,
    [property: JsonPropertyName("sha256")] string Sha256,
    [property: JsonPropertyName("chunkSize")] uint ChunkSize,
    [property: JsonPropertyName("burn")] bool? Burn = null,
    [property: JsonPropertyName("aesKey")] string? AesKey = null,
    [property: JsonPropertyName("iv")] string? Iv = null) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FileOffer;
}

/// <summary>同意接收文件。</summary>
public sealed record FileAccept(
    [property: JsonPropertyName("fileId")] uint FileId) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FileAccept;
}

/// <summary>拒绝接收文件。</summary>
public sealed record FileReject(
    [property: JsonPropertyName("fileId")] uint FileId,
    [property: JsonPropertyName("reason")] string Reason) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FileReject;
}

/// <summary>文件发送完毕，接收方据此校验整体 SHA-256。</summary>
public sealed record FileDone(
    [property: JsonPropertyName("fileId")] uint FileId,
    [property: JsonPropertyName("sha256")] string Sha256) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FileDone;
}

/// <summary>文件通道错误。</summary>
public sealed record FileError(
    [property: JsonPropertyName("fileId")] uint FileId,
    [property: JsonPropertyName("reason")] string Reason) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.FileError;
}

/// <summary>关闭会话前的礼貌帧。</summary>
public sealed record Bye(
    [property: JsonPropertyName("reason")] string Reason) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.Bye;
}
