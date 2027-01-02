using System.Text.Json;
using System.Text.Json.Serialization;

namespace Peerline.Server.Protocol;

/// <summary>
/// 消息负载的 JSON 编解码：按帧头 <c>type</c> 把字节解成具体消息类型。
/// </summary>
/// <remarks>
/// 与 Rust 侧 <c>peerline-protocol::msg</c> 是同一份协议的两种实现，字段一致性由
/// <c>docs/protocol/fixtures/</c> 的契约样本锁住（<c>docs/protocol.md</c> §9）。
/// </remarks>
public static class MessageCodec
{
    /// <summary>
    /// 全局序列化配置。线上字段名由各消息上的 <see cref="JsonPropertyNameAttribute"/> 显式声明，
    /// 因此这里不设命名策略；枚举统一序列化为 snake_case（如 <c>pending_in</c>）。
    /// </summary>
    public static JsonSerializerOptions JsonOptions { get; } = new()
    {
        // 容忍大小写差异：字段名拼错成 UserId 时仍然失败，但不会被大小写差异误伤。
        PropertyNameCaseInsensitive = true,
        Converters = { new JsonStringEnumConverter(JsonNamingPolicy.SnakeCaseLower) },
    };

    /// <summary>
    /// 按 <paramref name="type"/> 反序列化负载。
    /// </summary>
    /// <returns>
    /// 解析出的消息；<paramref name="type"/> 未定义时返回 <c>null</c>（向前兼容：新版本消息到达旧版本应忽略，见 §6）。
    /// </returns>
    /// <exception cref="ProtocolException">
    /// 负载不是合法 JSON、字段类型不符，或对二进制消息（<see cref="MessageType.FileChunk"/>）调用本方法。
    /// </exception>
    public static IMessage? Decode(MessageType type, ReadOnlySpan<byte> body) => type switch
    {
        MessageType.Login => Read<Login>(body),
        MessageType.LoginOk => Read<LoginOk>(body),
        MessageType.LoginErr => Read<LoginErr>(body),
        MessageType.Register => Read<Register>(body),
        MessageType.RegisterResult => Read<RegisterResult>(body),
        MessageType.Endpoint => Read<Endpoint>(body),
        MessageType.FriendListReq => Read<FriendListReq>(body),
        MessageType.FriendList => Read<FriendList>(body),
        MessageType.FriendSearch => Read<FriendSearch>(body),
        MessageType.FriendSearchResult => Read<FriendSearchResult>(body),
        MessageType.FriendAdd => Read<FriendAdd>(body),
        MessageType.FriendReq => Read<FriendReq>(body),
        MessageType.FriendAccept => Read<FriendAccept>(body),
        MessageType.FriendAdded => Read<FriendAdded>(body),
        MessageType.Presence => Read<Presence>(body),
        MessageType.PeerQuery => Read<PeerQuery>(body),
        MessageType.PeerEndpoint => Read<PeerEndpoint>(body),
        MessageType.Ping => Read<Ping>(body),
        MessageType.Pong => Read<Pong>(body),

        // 50–59：P2P 被动方身份反查段（协议 §3.2）。与 1–19 同属控制通道，只是编号分段，
        // 别因为落在 50 段就把它当 P2P 消息塞进 P2pMsg。
        MessageType.PeerIdentifyReq => Read<PeerIdentifyReq>(body),
        MessageType.PeerIdentify => Read<PeerIdentify>(body),

        // 60–69：好友域扩展段（协议 §3.1）。与 1–19 同属控制通道，只是编号分段。
        MessageType.FriendPendingReq => Read<FriendPendingReq>(body),
        MessageType.FriendPending => Read<FriendPending>(body),
        MessageType.FriendAddResult => Read<FriendAddResult>(body),
        MessageType.FriendAcceptResult => Read<FriendAcceptResult>(body),
        MessageType.FriendReject => Read<FriendReject>(body),
        MessageType.FriendRejectResult => Read<FriendRejectResult>(body),
        MessageType.FriendProfile => Read<FriendProfile>(body),

        // 70–79：账号扩展段（协议 §3.3）。同样跑在控制通道上，不是 P2P 消息。
        MessageType.ProfileUpdate => Read<ProfileUpdate>(body),
        MessageType.ProfileUpdated => Read<ProfileUpdated>(body),
        MessageType.AllocAccount => Read<AllocAccount>(body),
        MessageType.AllocAccountOk => Read<AllocAccountOk>(body),
        MessageType.ChangePassword => Read<ChangePassword>(body),
        MessageType.ChangePasswordResult => Read<ChangePasswordResult>(body),

        MessageType.Hello => Read<Hello>(body),
        MessageType.Text => Read<Text>(body),
        MessageType.Ack => Read<Ack>(body),
        MessageType.Typing => Read<Typing>(body),
        MessageType.Read => Read<Read>(body),
        MessageType.P2pPing => Read<P2pPing>(body),
        MessageType.P2pPong => Read<P2pPong>(body),
        MessageType.FileOffer => Read<FileOffer>(body),
        MessageType.FileAccept => Read<FileAccept>(body),
        MessageType.FileReject => Read<FileReject>(body),
        MessageType.FileDone => Read<FileDone>(body),
        MessageType.FileError => Read<FileError>(body),
        MessageType.Bye => Read<Bye>(body),

        // 二进制块帧必须在调用本方法之前分流（协议 §4.1），走到这里说明调用方漏了分支。
        // 这里显式失败而不是返回 null：null 的语义是「未知类型，忽略」，静默丢掉文件块会变成难查的卡死。
        MessageType.FileChunk => throw new ProtocolException(
            "FILE_CHUNK 的负载是二进制（fileId|seq|data），不走 JSON 解码"),

        // 未知 type：向前兼容，忽略该帧。
        _ => null,
    };

    /// <summary>把一条消息序列化为 JSON 负载（不含 8 字节帧头）。</summary>
    /// <exception cref="ArgumentNullException"><paramref name="message"/> 为 <c>null</c>。</exception>
    public static byte[] Encode(IMessage message)
    {
        ArgumentNullException.ThrowIfNull(message);

        // 用运行时类型序列化：按接口类型序列化只会拿到接口上声明的成员（这里只有被 JsonIgnore 的 Type），
        // 结果会是空对象。
        return JsonSerializer.SerializeToUtf8Bytes(message, message.GetType(), JsonOptions);
    }

    private static T Read<T>(ReadOnlySpan<byte> body)
        where T : IMessage
    {
        // 协议 §2.1 允许 body_len = 0 的纯信号帧，语义等价于空对象 {}。
        ReadOnlySpan<byte> payload = body.IsEmpty ? "{}"u8 : body;

        try
        {
            return JsonSerializer.Deserialize<T>(payload, JsonOptions)
                   ?? throw new ProtocolException($"负载为 null，无法解出 {typeof(T).Name}");
        }
        catch (JsonException ex)
        {
            throw new ProtocolException($"负载不是合法的 {typeof(T).Name} JSON：{ex.Message}", ex);
        }
    }
}
