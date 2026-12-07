using System.Net;
using System.Net.Security;
using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Net;
using Peerline.Server.Protocol;
using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 控制通道的业务帧守卫（决策 D4）：未认证连接不能发业务帧，token 失效要断开。
/// </summary>
/// <remarks>
/// 全部走真实 TLS：守卫挂在会话层，而会话层的正确性（读循环、写队列、关闭顺序）
/// 只有在真连接上才能验——用内存流测不到「1003 发出去了再断」这个顺序。
/// </remarks>
public sealed class SessionGuardTests
{
    private const string TestPassword = "Test#12345";

    /// <summary>未登录就发业务帧：回 1003 并断开，而不是只回错误继续留着连接。</summary>
    [Fact]
    public async Task 未登录发业务帧_回1003并断开()
    {
        await using var harness = await TestServerHarness.StartAsync(new FakeUserStore());
        await using var ssl = await harness.ConnectAsync();

        await TlsTestClient.SendAsync(ssl, new FriendListReq(), harness.Token);

        var (header, body) = await FrameReader.ReadAsync(ssl, harness.Token);
        Assert.Equal(MessageType.LoginErr, header.Type);

        var error = Assert.IsType<LoginErr>(MessageCodec.Decode(header.Type, body));
        Assert.Equal(ErrorCodes.InvalidToken, error.Code);

        // 回完 1003 必须断开：连接若还活着，攻击者就能无限次重放试探。
        await Assert.ThrowsAsync<EndOfStreamException>(
            async () => await FrameReader.ReadAsync(ssl, harness.Token));
    }

    /// <summary>登录之后业务帧放行：连接不被守卫断开。</summary>
    [Fact]
    public async Task 登录后业务帧放行_连接保持()
    {
        var store = new FakeUserStore();
        var stage1 = PasswordHasherTests.DeriveStage1(TestAccounts.Number("guard_1"), TestPassword);
        _ = await RegisterHandler.HandleAsync(store, new Register(TestAccounts.Number("guard_1"), stage1, "守卫"));

        await using var harness = await TestServerHarness.StartAsync(store);
        await using var ssl = await harness.ConnectAsync();

        await TlsTestClient.SendAsync(ssl, new Login(TestAccounts.Number("guard_1"), stage1), harness.Token);
        var (loginHeader, loginBody) = await FrameReader.ReadAsync(ssl, harness.Token);
        Assert.Equal(MessageType.LoginOk, loginHeader.Type);
        Assert.IsType<LoginOk>(MessageCodec.Decode(loginHeader.Type, loginBody));

        // 业务帧（好友列表请求）。它必须被真正处理并返回 FRIEND_LIST——
        // 若守卫误判，这里读到的会是 LoginErr 或直接流结束。
        await TlsTestClient.SendAsync(ssl, new FriendListReq(), harness.Token);

        var (listHeader, listBody) = await FrameReader.ReadAsync(ssl, harness.Token);
        Assert.Equal(MessageType.FriendList, listHeader.Type);
        Assert.IsType<FriendList>(MessageCodec.Decode(listHeader.Type, listBody));

        // 处理完业务帧连接必须还在：紧接的 PING 仍能拿到 PONG。
        await TlsTestClient.SendAsync(ssl, new Ping(), harness.Token);

        var (pongHeader, pongBody) = await FrameReader.ReadAsync(ssl, harness.Token);
        Assert.Equal(MessageType.Pong, pongHeader.Type);
        Assert.IsType<Pong>(MessageCodec.Decode(pongHeader.Type, pongBody));
    }

    /// <summary>决策 D5：同账号在新连接上登录，旧连接让位，新连接可用。</summary>
    [Fact]
    public async Task 同账号重复登录_旧连接被断开_新连接可用()
    {
        var store = new FakeUserStore();
        var stage1 = PasswordHasherTests.DeriveStage1(TestAccounts.Number("twin_1"), TestPassword);
        _ = await RegisterHandler.HandleAsync(store, new Register(TestAccounts.Number("twin_1"), stage1, "双开"));

        await using var harness = await TestServerHarness.StartAsync(store);

        // 第一条连接登录成功。
        await using var first = await harness.ConnectAsync();
        await TlsTestClient.SendAsync(first, new Login(TestAccounts.Number("twin_1"), stage1), harness.Token);
        var (firstHeader, _) = await FrameReader.ReadAsync(first, harness.Token);
        Assert.Equal(MessageType.LoginOk, firstHeader.Type);

        // 第二条连接用同一账号登录：它必须成功。
        await using var second = await harness.ConnectAsync();
        await TlsTestClient.SendAsync(second, new Login(TestAccounts.Number("twin_1"), stage1), harness.Token);
        var (secondHeader, _) = await FrameReader.ReadAsync(second, harness.Token);
        Assert.Equal(MessageType.LoginOk, secondHeader.Type);

        // 旧连接在后台被关闭：读到流结束即为证据。
        await Assert.ThrowsAsync<EndOfStreamException>(
            async () => await FrameReader.ReadAsync(first, harness.Token));

        // 新连接不受影响。
        await TlsTestClient.SendAsync(second, new Ping(), harness.Token);
        var (pongHeader, _) = await FrameReader.ReadAsync(second, harness.Token);
        Assert.Equal(MessageType.Pong, pongHeader.Type);
    }

    /// <summary>token 过期后，同一连接上的业务帧应被拒——登录成立过不等于永远成立。</summary>
    [Fact]
    public async Task token过期后业务帧被拒()
    {
        var store = new FakeUserStore();
        var stage1 = PasswordHasherTests.DeriveStage1(TestAccounts.Number("expire_1"), TestPassword);
        _ = await RegisterHandler.HandleAsync(store, new Register(TestAccounts.Number("expire_1"), stage1, "过期"));

        // 注入时钟：用 1 分钟的 TTL，再把表往前拨，不靠真的等。
        var now = DateTimeOffset.UtcNow;
        var issuer = new TokenIssuer(TimeSpan.FromMinutes(1), 10, () => now);

        await using var harness = await TestServerHarness.StartAsync(store, issuer: issuer);
        await using var ssl = await harness.ConnectAsync();

        await TlsTestClient.SendAsync(ssl, new Login(TestAccounts.Number("expire_1"), stage1), harness.Token);
        var (loginHeader, _) = await FrameReader.ReadAsync(ssl, harness.Token);
        Assert.Equal(MessageType.LoginOk, loginHeader.Type);

        now = now.AddMinutes(2);

        await TlsTestClient.SendAsync(ssl, new FriendListReq(), harness.Token);
        var (header, body) = await FrameReader.ReadAsync(ssl, harness.Token);
        Assert.Equal(MessageType.LoginErr, header.Type);
        Assert.Equal(ErrorCodes.InvalidToken, Assert.IsType<LoginErr>(MessageCodec.Decode(header.Type, body)).Code);

        await Assert.ThrowsAsync<EndOfStreamException>(
            async () => await FrameReader.ReadAsync(ssl, harness.Token));
    }

    /// <summary>搜索真的接进了会话分发：登录后发 FRIEND_SEARCH 能拿到结果帧，不是「暂未处理」。</summary>
    /// <remarks>
    /// 处理器单测覆盖不到这一层——漏写 <c>case FriendSearch</c> 时，单测全绿而线上毫无反应。
    /// </remarks>
    [Fact]
    public async Task 登录后搜索好友_返回结果帧()
    {
        var store = new FakeUserStore();
        var searcherStage1 = PasswordHasherTests.DeriveStage1(TestAccounts.Number("searcher_1"), TestPassword);
        var target = TestAccounts.Number("search_target_1");
        _ = await RegisterHandler.HandleAsync(store, new Register(TestAccounts.Number("searcher_1"), searcherStage1, "搜索者"));
        _ = await RegisterHandler.HandleAsync(store, new Register(
            target, PasswordHasherTests.DeriveStage1(target, TestPassword), "被搜到的人"));

        await using var harness = await TestServerHarness.StartAsync(store, friends: new FakeFriendStore());
        await using var ssl = await harness.ConnectAsync();

        await TlsTestClient.SendAsync(ssl, new Login(TestAccounts.Number("searcher_1"), searcherStage1), harness.Token);
        var (loginHeader, _) = await FrameReader.ReadAsync(ssl, harness.Token);
        Assert.Equal(MessageType.LoginOk, loginHeader.Type);

        // 搜索键现在是账号编号（昵称允许重名，不能当寻址用）。发完整编号走精确匹配路径。
        await TlsTestClient.SendAsync(ssl, new FriendSearch(target), harness.Token);

        var (header, body) = await FrameReader.ReadAsync(ssl, harness.Token);
        Assert.Equal(MessageType.FriendSearchResult, header.Type);

        var result = Assert.IsType<FriendSearchResult>(MessageCodec.Decode(header.Type, body));
        var item = Assert.Single(result.Items);
        Assert.Equal("被搜到的人", item.Nickname);
        Assert.Equal(Relation.None, item.Relation);
    }

    /// <summary>登录即上线、断开即下线：目录状态与连接生命周期一致。</summary>
    [Fact]
    public async Task 登录后在线_断开后离线()
    {
        var store = new FakeUserStore();
        var stage1 = PasswordHasherTests.DeriveStage1(TestAccounts.Number("presence_1"), TestPassword);
        _ = await RegisterHandler.HandleAsync(store, new Register(TestAccounts.Number("presence_1"), stage1, "在线"));

        var registry = new SessionRegistry();
        await using var harness = await TestServerHarness.StartAsync(store, registry: registry);

        string userId;
        await using (var ssl = await harness.ConnectAsync())
        {
            await TlsTestClient.SendAsync(ssl, new Login(TestAccounts.Number("presence_1"), stage1), harness.Token);
            var (header, body) = await FrameReader.ReadAsync(ssl, harness.Token);
            Assert.Equal(MessageType.LoginOk, header.Type);
            userId = Assert.IsType<LoginOk>(MessageCodec.Decode(header.Type, body)).UserId;

            Assert.True(registry.IsOnline(userId));
        }

        // 断开是异步收尾：给会话一点时间跑完 finally。
        await WaitUntilAsync(() => !registry.IsOnline(userId), TimeSpan.FromSeconds(5));
        Assert.False(registry.IsOnline(userId));
    }

    /// <summary>轮询等待条件成立；超时即断言失败（不用固定 sleep 猜时间）。</summary>
    private static async Task WaitUntilAsync(Func<bool> condition, TimeSpan timeout)
    {
        var deadline = DateTime.UtcNow + timeout;
        while (DateTime.UtcNow < deadline)
        {
            if (condition())
            {
                return;
            }

            await Task.Delay(20);
        }

        Assert.True(condition(), $"等待条件成立超过 {timeout.TotalSeconds:0.#} 秒");
    }
}
