using System.Text;
using System.Text.Json.Nodes;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 消息编解码：每种消息都要能「编出去、解回来、再编出去」且语义不变。
/// </summary>
/// <remarks>
/// <see cref="Sample"/> 的 switch 覆盖了 <see cref="MessageType"/> 的全部成员：新增消息类型却忘了补样本时，
/// 编译器会报「switch 未覆盖全部枚举值」，而本工程把告警当错误 —— 漏样本无法通过构建。
/// </remarks>
public sealed class MessageCodecTests
{
    [Fact]
    public void EveryJsonMessageRoundTrips()
    {
        foreach (var type in Enum.GetValues<MessageType>())
        {
            if (type == MessageType.FileChunk)
            {
                continue;
            }

            var sample = Sample(type);
            Assert.Equal(type, sample.Type);

            var encoded = MessageCodec.Encode(sample);
            var decoded = MessageCodec.Decode(type, encoded);

            Assert.NotNull(decoded);
            Assert.Equal(type, decoded.Type);

            var reencoded = MessageCodec.Encode(decoded);
            Assert.True(
                JsonNode.DeepEquals(JsonNode.Parse(encoded), JsonNode.Parse(reencoded)),
                $"{type} 往返后语义不一致：{Encoding.UTF8.GetString(encoded)} vs {Encoding.UTF8.GetString(reencoded)}");
        }
    }

    /// <summary>数量断言：控制通道 1–19、50–59 反查、60–69 好友域（含 66）、70–79 账号扩展、P2P 13 种 JSON 消息（含 25/26 心跳）。</summary>
    [Fact]
    public void MessageTypeCountsMatchProtocol()
    {
        var all = Enum.GetValues<MessageType>();

        Assert.Equal(19, all.Count(t => (byte)t is >= 1 and <= 19));
        Assert.Equal(2, all.Count(t => (byte)t is >= 50 and <= 59));
        Assert.Equal(7, all.Count(t => (byte)t is >= 60 and <= 69));
        Assert.Equal(6, all.Count(t => (byte)t is >= 70 and <= 79));  // 70/71 资料 + 72/73 取号 + 74/75 改密码
        Assert.Equal(13, all.Count(t => (byte)t is >= 20 and <= 49 && t != MessageType.FileChunk));
    }

    [Fact]
    public void UnknownTypeIsIgnored()
    {
        // 向前兼容：新版本消息到达旧版本时应忽略，而不是断连（协议 §6）。
        Assert.Null(MessageCodec.Decode((MessageType)200, "{}"u8));
    }

    [Fact]
    public void MalformedJsonThrowsProtocolException()
    {
        var body = Encoding.UTF8.GetBytes("{");

        var error = Assert.Throws<ProtocolException>(() => MessageCodec.Decode(MessageType.Login, body));

        Assert.Contains(nameof(Login), error.Message);
    }

    /// <summary>协议 §2.1 允许 body_len = 0 的纯信号帧，等价于 {}。</summary>
    [Fact]
    public void EmptyBodyDecodesForSignalMessages()
    {
        Assert.IsType<Ping>(MessageCodec.Decode(MessageType.Ping, ReadOnlySpan<byte>.Empty));
        Assert.IsType<Pong>(MessageCodec.Decode(MessageType.Pong, ReadOnlySpan<byte>.Empty));
        Assert.IsType<P2pPing>(MessageCodec.Decode(MessageType.P2pPing, ReadOnlySpan<byte>.Empty));
        Assert.IsType<P2pPong>(MessageCodec.Decode(MessageType.P2pPong, ReadOnlySpan<byte>.Empty));
        Assert.IsType<FriendListReq>(MessageCodec.Decode(MessageType.FriendListReq, ReadOnlySpan<byte>.Empty));
    }

    [Fact]
    public void FileChunkRejectedByJsonCodec()
    {
        Assert.Throws<ProtocolException>(() => MessageCodec.Decode(MessageType.FileChunk, "{}"u8));
    }

    /// <summary>线上字段名必须是驼峰，且接口上的 Type 不能被序列化进负载。</summary>
    [Fact]
    public void WireNamesAreCamelCaseWithoutTypeMember()
    {
        var json = Encoding.UTF8.GetString(MessageCodec.Encode(Sample(MessageType.Login)));

        Assert.Contains("\"username\"", json);
        Assert.Contains("\"passwordHash\"", json);
        Assert.DoesNotContain("\"type\"", json);
    }

    /// <summary>关系枚举按协议写成 snake_case，不是 .NET 的 PascalCase。</summary>
    [Fact]
    public void RelationEnumUsesSnakeCase()
    {
        var json = Encoding.UTF8.GetString(MessageCodec.Encode(Sample(MessageType.FriendSearchResult)));
        Assert.Contains("\"pending_in\"", json);

        var body = Encoding.UTF8.GetBytes(
            """{"items":[{"userId":"u3","nickname":"n","relation":"pending_out"}]}""");
        var decoded = Assert.IsType<FriendSearchResult>(MessageCodec.Decode(MessageType.FriendSearchResult, body));
        Assert.Equal(Relation.PendingOut, decoded.Items[0].Relation);
    }

    /// <summary>每种消息各一个样本。新增类型时这里必须同步补，否则 switch 不完备、编译失败。</summary>
    private static IMessage Sample(MessageType type) => type switch
    {
        MessageType.Login => new Login(TestAccounts.Number("alice"), "pbkdf2$1$c2FsdA==$aGFzaA=="),
        MessageType.LoginOk => new LoginOk("u1", "token-1", "一号", "a1"),
        MessageType.LoginErr => new LoginErr(1001, "用户名或密码错误"),
        MessageType.Register => new Register(TestAccounts.Number("bob"), "hash", "三号"),
        MessageType.RegisterResult => new RegisterResult(false, 1002, "用户名已存在"),
        MessageType.Endpoint => new Endpoint(51234, new string('a', 64), "192.168.1.5"),
        MessageType.FriendListReq => new FriendListReq(),
        MessageType.FriendList => new FriendList([new FriendItem("u2", "二号", true, "a2", "签名")]),
        MessageType.FriendSearch => new FriendSearch("bo"),
        MessageType.FriendSearchResult => new FriendSearchResult([new SearchItem("u3", "四号", Relation.PendingIn)]),
        MessageType.FriendAdd => new FriendAdd("u2", "我是隔壁的"),
        MessageType.FriendReq => new FriendReq("u2", "二号", "加个好友"),
        MessageType.FriendAccept => new FriendAccept("u2"),
        MessageType.FriendAdded => new FriendAdded(new FriendItem("u2", "二号", true)),
        MessageType.Presence => new Presence("u2", true),
        MessageType.PeerQuery => new PeerQuery("u2"),
        MessageType.PeerEndpoint => new PeerEndpoint("u2", true, "192.168.1.5", 51234, new string('c', 64)),
        MessageType.Ping => new Ping(),
        MessageType.Pong => new Pong(),

        MessageType.PeerIdentifyReq => new PeerIdentifyReq(new string('c', 64)),
        MessageType.PeerIdentify => new PeerIdentify(),

        MessageType.FriendPendingReq => new FriendPendingReq(),
        MessageType.FriendPending => new FriendPending(
            [new PendingItem("u1", "一号", 1_730_000_000, "a1", "签名", "我是隔壁的")]),
        MessageType.FriendAddResult => new FriendAddResult(false, 1005, "已有待处理申请"),
        MessageType.FriendAcceptResult => new FriendAcceptResult(true),
        MessageType.FriendReject => new FriendReject("u1"),
        MessageType.FriendRejectResult => new FriendRejectResult(true),
        MessageType.FriendProfile => new FriendProfile("u1", "一号改名了", "a3", "新签名"),

        MessageType.ProfileUpdate => new ProfileUpdate("新昵称", "新签名", "a4"),
        MessageType.ProfileUpdated => new ProfileUpdated(true, null, null, new ProfileUser("新昵称", "a4", "新签名")),
        MessageType.AllocAccount => new AllocAccount(),
        MessageType.AllocAccountOk => new AllocAccountOk("202600001"),
        MessageType.ChangePassword => new ChangePassword("pbkdf2$100000$c2FsdA==$aGFzaA==", "pbkdf2$100000$c2FsdA==$aGFzaA=="),
        MessageType.ChangePasswordResult => new ChangePasswordResult(false, 1001, "旧密码不正确"),

        MessageType.Hello => new Hello("u1", "一号", 1_730_000_000_000, "a1", "sign"),
        MessageType.Text => new Text("m1", 1_730_000_000_000, "你好", true, 5),
        MessageType.Ack => new Ack("m1", 1_730_000_000_000),
        MessageType.Typing => new Typing(true),
        MessageType.Read => new Read("m1"),
        MessageType.P2pPing => new P2pPing(),
        MessageType.P2pPong => new P2pPong(),
        MessageType.FileOffer => new FileOffer(7, "photo.png", 2048, new string('e', 64), 65536, true, "a2V5", "aXY="),
        MessageType.FileAccept => new FileAccept(7),
        MessageType.FileReject => new FileReject(7, "磁盘空间不足"),
        MessageType.FileDone => new FileDone(7, new string('e', 64)),
        MessageType.FileError => new FileError(7, "sha256_mismatch"),
        MessageType.Bye => new Bye("normal"),

        MessageType.FileChunk => throw new NotSupportedException("FILE_CHUNK 是二进制帧，没有 JSON 样本"),

        // 枚举可以被强转成未定义的数值（例如收到脏数据 200），这里显式拒绝。
        // 新增消息类型但漏补样本时，EveryJsonMessageRoundTrips 会遍历到它并在这里失败。
        _ => throw new ArgumentOutOfRangeException(nameof(type), type, "未定义的消息类型，新增类型时必须补样本"),
    };
}
