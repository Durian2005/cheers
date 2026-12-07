using System.Net.Security;
using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 身份反查的端到端路径：两条真实 TLS 连接，验证"被动方握完手回来问指纹是谁，服务端真的答。
/// </summary>
/// <remarks>
/// 处理器单测验不了 <c>case PeerIdentifyReq</c> 是否接进了分发——漏写那一行时，
/// 单测全绿、日志里只有一句"暂未处理的消息"，而客户端的表现是 P2P 超时。
/// 这正是 M2 时代踩过的坑，所以每条新帧都要有一条真连接用例。
///
/// <para>
/// 同时锁住"未认证发 50 会被守卫拦下"：50 不在白名单里，靠的是守卫的默认拒绝，
/// 而不是这个处理器自己判断。默认拒绝一旦被改成默认放行，这条用例会立刻红。
/// </para>
/// </remarks>
public sealed class PeerIdentifyFlowTests
{
    private const string Password = "Test#12345";

    [Fact]
    public async Task 好友上报端点后_反查能拿到他的userId()
    {
        var users = new FakeUserStore();
        var friends = new FakeFriendStore();
        var alice = await RegisterAsync(users, TestAccounts.Number("id_alice"), "爱丽丝");
        var bob = await RegisterAsync(users, TestAccounts.Number("id_bob"), "鲍勃");
        friends.AddFriend(alice.UserId, bob.UserId);

        await using var harness = await TestServerHarness.StartAsync(users, friends);

        // A 上报自己的 P2P 端点与证书指纹。
        const string fingerprint = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        await using var aliceSsl = await harness.ConnectAsync();
        await LoginAsync(aliceSsl, harness, TestAccounts.Number("id_alice"));
        await TlsTestClient.SendAsync(
            aliceSsl, new Endpoint((ushort)51234, fingerprint, "10.0.0.7"), harness.Token);

        // B 是 A 的好友：他拿同一张指纹反查，必须得到 A 的 userId。
        await using var bobSsl = await harness.ConnectAsync();
        await LoginAsync(bobSsl, harness, TestAccounts.Number("id_bob"));

        var result = await IdentifyAsync(bobSsl, harness, fingerprint);
        Assert.Equal(alice.UserId, result.UserId);
    }

    [Fact]
    public async Task 非好友反查同一张指纹_拿到缺省()
    {
        var users = new FakeUserStore();
        var friends = new FakeFriendStore();
        var alice = await RegisterAsync(users, TestAccounts.Number("id2_alice"), "爱丽丝");
        var eve = await RegisterAsync(users, TestAccounts.Number("id2_eve"), "路人");

        // 注意：这里没有 AddFriend —— 两人毫无关系。
        await using var harness = await TestServerHarness.StartAsync(users, friends);

        const string fingerprint = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        await using var aliceSsl = await harness.ConnectAsync();
        await LoginAsync(aliceSsl, harness, TestAccounts.Number("id2_alice"));
        await TlsTestClient.SendAsync(
            aliceSsl, new Endpoint((ushort)51234, fingerprint, "10.0.0.7"), harness.Token);

        await using var eveSsl = await harness.ConnectAsync();
        await LoginAsync(eveSsl, harness, TestAccounts.Number("id2_eve"));

        // 指纹是真实存在的（A 刚上报），但 Eve 不是 A 的好友。
        // 结果必须与"这张指纹根本不存在"逐字节相同，否则这个接口就成了映射器。
        var result = await IdentifyAsync(eveSsl, harness, fingerprint);
        Assert.Null(result.UserId);
    }

    [Fact]
    public async Task 未认证发反查_回1003并断开()
    {
        var users = new FakeUserStore();
        await using var harness = await TestServerHarness.StartAsync(users);
        await using var ssl = await harness.ConnectAsync();

        // 50 不在守卫白名单（只有 LOGIN / REGISTER / PING），应被当作业务帧拒绝。
        await TlsTestClient.SendAsync(
            ssl, new PeerIdentifyReq(new string('a', 64)), harness.Token);

        var (header, body) = await TlsTestClient.ReceiveAsync(ssl, harness.Token);
        Assert.Equal(MessageType.LoginErr, header.Type);
        Assert.Equal(
            ErrorCodes.InvalidToken,
            Assert.IsType<LoginErr>(MessageCodec.Decode(header.Type, body)).Code);

        await Assert.ThrowsAsync<EndOfStreamException>(
            async () => await TlsTestClient.ReceiveAsync(ssl, harness.Token));
    }

    /// <summary>发一次反查并读到 <see cref="PeerIdentify"/>（跳过 PRESENCE 之类的推送）。</summary>
    private static async Task<PeerIdentify> IdentifyAsync(
        SslStream ssl,
        TestServerHarness harness,
        string fingerprint)
    {
        await TlsTestClient.SendAsync(ssl, new PeerIdentifyReq(fingerprint), harness.Token);

        for (var i = 0; i < 20; i++)
        {
            var (header, body) = await TlsTestClient.ReceiveAsync(ssl, harness.Token);
            if (header.Type != MessageType.PeerIdentify)
            {
                continue;
            }

            return Assert.IsType<PeerIdentify>(MessageCodec.Decode(header.Type, body));
        }

        throw new Xunit.Sdk.XunitException("连续 20 帧都没等到 PEER_IDENTIFY");
    }

    private static async Task<UserRecord> RegisterAsync(FakeUserStore store, string username, string nickname)
    {
        var stage1 = PasswordHasherTests.DeriveStage1(username, Password);
        var result = await RegisterHandler.HandleAsync(store, new Register(username, stage1, nickname));
        Assert.True(result.Ok);

        var record = await store.FindByUsernameAsync(username);
        Assert.NotNull(record);
        return record;
    }

    private static async Task<LoginOk> LoginAsync(SslStream ssl, TestServerHarness harness, string username)
    {
        await TlsTestClient.SendAsync(
            ssl,
            new Login(username, PasswordHasherTests.DeriveStage1(username, Password)),
            harness.Token);

        var (header, body) = await TlsTestClient.ReceiveAsync(ssl, harness.Token);
        Assert.Equal(MessageType.LoginOk, header.Type);
        return Assert.IsType<LoginOk>(MessageCodec.Decode(header.Type, body));
    }
}
