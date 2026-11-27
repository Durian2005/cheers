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
public sealed record SearchItem(
    [property: JsonPropertyName("userId")] string UserId,
    [property: JsonPropertyName("nickname")] string Nickname,
    [property: JsonPropertyName("relation")] Relation Relation,
    [property: JsonPropertyName("avatar")] string? Avatar = null);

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
public sealed record LoginOk(
    [property: JsonPropertyName("userId")] string UserId,
    [property: JsonPropertyName("token")] string Token,
    [property: JsonPropertyName("nickname")] string Nickname,
    [property: JsonPropertyName("avatar")] string? Avatar = null) : IMessage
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

// ---------------------------------------------------------------------------
// P2P 通道（客户端 ↔ 客户端，type 20–49）
// ---------------------------------------------------------------------------

/// <summary>
/// 建连后的第一个帧：声明自己是谁。
/// </summary>
/// <remarks>
/// 它只是「声明」。被动方必须拿这里的 <paramref name="UserId"/> 与 TLS 证书指纹反查出的身份比对，
/// 否则任何人都能自称是别人（<c>docs/protocol.md</c> §7 待决项）。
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

/// <summary>已读回执。本期协议保留、产品暂不使用。</summary>
public sealed record Read(
    [property: JsonPropertyName("msgId")] string MsgId) : IMessage
{
    /// <inheritdoc/>
    [JsonIgnore]
    public MessageType Type => MessageType.Read;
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
