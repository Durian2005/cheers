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
        var alice = await RegisterAsync(store, TestAccounts.Number("flow_alice"), "爱丽丝");
        var bob = await RegisterAsync(store, TestAccounts.Number("flow_bob"), "鲍勃");

        await using var harness = await TestServerHarness.StartAsync(store);

        // 先让 bob 上线，申请到达时他才在目录里。
        await using var bobSsl = await harness.ConnectAsync();
        var bobLogin = await LoginAsync(bobSsl, harness, TestAccounts.Number("flow_bob"));
        Assert.Equal(bob.UserId, bobLogin.UserId);

        await using var aliceSsl = await harness.ConnectAsync();
        var aliceLogin = await LoginAsync(aliceSsl, harness, TestAccounts.Number("flow_alice"));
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
        var alice = await RegisterAsync(store, TestAccounts.Number("off_alice"), "离线申请者");
        var bob = await RegisterAsync(store, TestAccounts.Number("off_bob"), "不在线的人");
        var friends = new FakeFriendStore();

        await using var harness = await TestServerHarness.StartAsync(store, friends: friends);

        await using var aliceSsl = await harness.ConnectAsync();
        await LoginAsync(aliceSsl, harness, TestAccounts.Number("off_alice"));

        await TlsTestClient.SendAsync(aliceSsl, new FriendAdd(bob.UserId), harness.Token);

        var (header, body) = await TlsTestClient.ReceiveAsync(aliceSsl, harness.Token);
        Assert.Equal(MessageType.FriendAddResult, header.Type);
        Assert.True(Assert.IsType<FriendAddResult>(MessageCodec.Decode(header.Type, body)).Ok);

        Assert.Equal(1, friends.PendingCount);
        Assert.False(harness.Registry.IsOnline(bob.UserId));
    }

    /// <summary>完整闭环：申请 → 对方拉待处理 → 同意 → 双方各收到一条好友通知。</summary>
    [Fact]
    public async Task 申请到同意_双方各收到一条好友通知()
    {
        var store = new FakeUserStore();
        var alice = await RegisterAsync(store, TestAccounts.Number("loop_alice"), "爱丽丝");
        var bob = await RegisterAsync(store, TestAccounts.Number("loop_bob"), "鲍勃");

        await using var harness = await TestServerHarness.StartAsync(store);

        await using var bobSsl = await harness.ConnectAsync();
        var bobLogin = await LoginAsync(bobSsl, harness, TestAccounts.Number("loop_bob"));

        await using var aliceSsl = await harness.ConnectAsync();
        var aliceLogin = await LoginAsync(aliceSsl, harness, TestAccounts.Number("loop_alice"));

        // alice 发申请：自己拿结果，bob 拿推送。
        await TlsTestClient.SendAsync(aliceSsl, new FriendAdd(bob.UserId, "求加"), harness.Token);
        var (addHeader, addBody) = await TlsTestClient.ReceiveAsync(aliceSsl, harness.Token);
        Assert.True(Assert.IsType<FriendAddResult>(MessageCodec.Decode(addHeader.Type, addBody)).Ok);

        var (reqHeader, reqBody) = await TlsTestClient.ReceiveAsync(bobSsl, harness.Token);
        Assert.Equal(MessageType.FriendReq, reqHeader.Type);
        _ = MessageCodec.Decode(reqHeader.Type, reqBody);

        // bob 拉一次待处理列表：离线期间到达的申请靠这条链路补齐。
        await TlsTestClient.SendAsync(bobSsl, new FriendPendingReq(), harness.Token);
        var (pendingHeader, pendingBody) = await TlsTestClient.ReceiveAsync(bobSsl, harness.Token);
        Assert.Equal(MessageType.FriendPending, pendingHeader.Type);

        var pending = Assert.IsType<FriendPending>(MessageCodec.Decode(pendingHeader.Type, pendingBody));
        var item = Assert.Single(pending.Items);
        Assert.Equal(aliceLogin.UserId, item.FromUserId);
        Assert.Equal("爱丽丝", item.Nickname);
        Assert.Equal("求加", item.Message);

        // bob 同意：先拿回执，再拿自己那条 FRIEND_ADDED。
        await TlsTestClient.SendAsync(bobSsl, new FriendAccept(alice.UserId), harness.Token);

        var (resultHeader, resultBody) = await TlsTestClient.ReceiveAsync(bobSsl, harness.Token);
        Assert.Equal(MessageType.FriendAcceptResult, resultHeader.Type);
        Assert.True(Assert.IsType<FriendAcceptResult>(MessageCodec.Decode(resultHeader.Type, resultBody)).Ok);

        var (selfHeader, selfBody) = await TlsTestClient.ReceiveAsync(bobSsl, harness.Token);
        Assert.Equal(MessageType.FriendAdded, selfHeader.Type);
        var selfAdded = Assert.IsType<FriendAdded>(MessageCodec.Decode(selfHeader.Type, selfBody));
        Assert.Equal(aliceLogin.UserId, selfAdded.Friend.UserId);
        Assert.True(selfAdded.Friend.Online);   // alice 此刻在线

        // alice 收到推来的那条，内容是 bob 的资料。
        var (peerHeader, peerBody) = await TlsTestClient.ReceiveAsync(aliceSsl, harness.Token);
        Assert.Equal(MessageType.FriendAdded, peerHeader.Type);
        var peerAdded = Assert.IsType<FriendAdded>(MessageCodec.Decode(peerHeader.Type, peerBody));
        Assert.Equal(bobLogin.UserId, peerAdded.Friend.UserId);
        Assert.Equal("鲍勃", peerAdded.Friend.Nickname);
    }

    /// <summary>拒绝之后申请方什么都收不到（FR-F3）：下一帧必须是它自己 PING 的回 PONG。</summary>
    [Fact]
    public async Task 拒绝后_申请方收不到任何通知()
    {
        var store = new FakeUserStore();
        var alice = await RegisterAsync(store, TestAccounts.Number("rej_alice"), "被拒的人");
        var bob = await RegisterAsync(store, TestAccounts.Number("rej_bob"), "拒绝的人");

        await using var harness = await TestServerHarness.StartAsync(store);

        await using var bobSsl = await harness.ConnectAsync();
        await LoginAsync(bobSsl, harness, TestAccounts.Number("rej_bob"));

        await using var aliceSsl = await harness.ConnectAsync();
        await LoginAsync(aliceSsl, harness, TestAccounts.Number("rej_alice"));

        await TlsTestClient.SendAsync(aliceSsl, new FriendAdd(bob.UserId), harness.Token);
        _ = await TlsTestClient.ReceiveAsync(aliceSsl, harness.Token);   // 结果帧
        _ = await TlsTestClient.ReceiveAsync(bobSsl, harness.Token);     // 推送

        await TlsTestClient.SendAsync(bobSsl, new FriendReject(alice.UserId), harness.Token);
        var (rejectHeader, rejectBody) = await TlsTestClient.ReceiveAsync(bobSsl, harness.Token);
        Assert.Equal(MessageType.FriendRejectResult, rejectHeader.Type);
        Assert.True(Assert.IsType<FriendRejectResult>(MessageCodec.Decode(rejectHeader.Type, rejectBody)).Ok);

        // alice 发 PING：若拒绝真的发了通知，这里读到的会先是一帧 FRIEND_ADDED/别的推送。
        await TlsTestClient.SendAsync(aliceSsl, new Ping(), harness.Token);
        var (header, _) = await TlsTestClient.ReceiveAsync(aliceSsl, harness.Token);
        Assert.Equal(MessageType.Pong, header.Type);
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
