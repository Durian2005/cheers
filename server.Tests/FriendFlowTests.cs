using System.Net.Security;
using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 好友申请的两条端到端路径：对方在线要收到推送，对方离线要静默成功。
/// </summary>
/// <remarks>
/// 处理器单测只能验「要不要推」，验不了「推给了谁」——跨会话写是本项目最容易串台的地方
/// （写错 <c>Session</c> 就变成自己发给自己）。这里用两条真实 TLS 连接把它钉住。
/// </remarks>
public sealed class FriendFlowTests
{
    private const string Password = "Test#12345";

    [Fact]
    public async Task 对方在线_收到申请推送_申请方只收到结果帧()
    {
        var store = new FakeUserStore();
        var alice = await RegisterAsync(store, "flow_alice", "爱丽丝");
        var bob = await RegisterAsync(store, "flow_bob", "鲍勃");

        await using var harness = await TestServerHarness.StartAsync(store);

        // 先让 bob 上线，申请到达时他才在目录里。
        await using var bobSsl = await harness.ConnectAsync();
        var bobLogin = await LoginAsync(bobSsl, harness, "flow_bob");
        Assert.Equal(bob.UserId, bobLogin.UserId);

        await using var aliceSsl = await harness.ConnectAsync();
        var aliceLogin = await LoginAsync(aliceSsl, harness, "flow_alice");
        Assert.Equal(alice.UserId, aliceLogin.UserId);

        // alice 发申请。
        await TlsTestClient.SendAsync(aliceSsl, new FriendAdd(bob.UserId, "你好，加个好友"), harness.Token);

        // alice 只应收到结果帧，不应收到自己发出去的推送。
        var (resultHeader, resultBody) = await TlsTestClient.ReceiveAsync(aliceSsl, harness.Token);
        Assert.Equal(MessageType.FriendAddResult, resultHeader.Type);
        Assert.True(Assert.IsType<FriendAddResult>(MessageCodec.Decode(resultHeader.Type, resultBody)).Ok);

        // bob 收到推送，且带申请人昵称与验证消息。
        var (notifyHeader, notifyBody) = await TlsTestClient.ReceiveAsync(bobSsl, harness.Token);
        Assert.Equal(MessageType.FriendReq, notifyHeader.Type);

        var notification = Assert.IsType<FriendReq>(MessageCodec.Decode(notifyHeader.Type, notifyBody));
        Assert.Equal(alice.UserId, notification.FromUserId);
        Assert.Equal("爱丽丝", notification.Nickname);
        Assert.Equal("你好，加个好友", notification.Message);
    }

    /// <summary>对方不在线：申请照常落库并回成功，不因为「推不出去」而报错。</summary>
    /// <remarks>
    /// 这是 ADR-002 的延伸：服务端不代存待推队列，离线时消息就丢掉推送这一步，
    /// 对方上线后靠 FRIEND_PENDING 补齐（T2.4）。若这里报错，用户会看到「加好友失败」，
    /// 而实际上申请已经存下了——那是最糟的一种不一致。
    /// </remarks>
    [Fact]
    public async Task 对方离线_申请仍成功()
    {
        var store = new FakeUserStore();
        var alice = await RegisterAsync(store, "off_alice", "离线申请者");
        var bob = await RegisterAsync(store, "off_bob", "不在线的人");
        var friends = new FakeFriendStore();

        await using var harness = await TestServerHarness.StartAsync(store, friends: friends);

        await using var aliceSsl = await harness.ConnectAsync();
        await LoginAsync(aliceSsl, harness, "off_alice");

        await TlsTestClient.SendAsync(aliceSsl, new FriendAdd(bob.UserId), harness.Token);

        var (header, body) = await TlsTestClient.ReceiveAsync(aliceSsl, harness.Token);
        Assert.Equal(MessageType.FriendAddResult, header.Type);
        Assert.True(Assert.IsType<FriendAddResult>(MessageCodec.Decode(header.Type, body)).Ok);

        Assert.Equal(1, friends.PendingCount);
        Assert.False(harness.Registry.IsOnline(bob.UserId));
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
