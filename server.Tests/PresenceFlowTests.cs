using System.Net.Security;
using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 在线状态广播的端到端：好友上线/下线要收到 PRESENCE，非好友则收不到。
/// </summary>
/// <remarks>
/// 这两条是 T2.1 的 <c>NullPresenceNotifier</c> 换成 <c>FriendPresenceNotifier</c> 之后的验收。
/// 广播范围的正确性比时序更值得钉：如果实现成了全量广播，「谁能看到我几点上线」就变成
/// 所有登录用户——那是信息泄露，不是功能缺陷。
/// </remarks>
public sealed class PresenceFlowTests
{
    private const string Password = "Test#12345";

    [Fact]
    public async Task 好友上线与断线_都收到PRESENCE()
    {
        var store = new FakeUserStore();
        var alice = await RegisterAsync(store, TestAccounts.Number("pre_alice"), "爱丽丝");
        var bob = await RegisterAsync(store, TestAccounts.Number("pre_bob"), "鲍勃");

        var friends = new FakeFriendStore();
        friends.AddFriend(alice.UserId, bob.UserId);

        await using var harness = await TestServerHarness.StartAsync(store, friends: friends);

        // B 先上线，此时 A 还没登录，B 不会收到任何推送。
        await using var bobSsl = await harness.ConnectAsync();
        var bobLogin = await LoginAsync(bobSsl, harness, TestAccounts.Number("pre_bob"));

        // A 登录 → B 应收到 PRESENCE{A, true}。
        await using var aliceSsl = await harness.ConnectAsync();
        var aliceLogin = await LoginAsync(aliceSsl, harness, TestAccounts.Number("pre_alice"));

        var (onlineHeader, onlineBody) = await TlsTestClient.ReceiveAsync(bobSsl, harness.Token);
        Assert.Equal(MessageType.Presence, onlineHeader.Type);
        var online = Assert.IsType<Presence>(MessageCodec.Decode(onlineHeader.Type, onlineBody));
        Assert.Equal(aliceLogin.UserId, online.UserId);
        Assert.True(online.Online);

        // A 断开（读循环会在对端关闭后结束）→ B 应收到 PRESENCE{A, false}。
        await aliceSsl.DisposeAsync();

        var (offlineHeader, offlineBody) = await TlsTestClient.ReceiveAsync(bobSsl, harness.Token);
        Assert.Equal(MessageType.Presence, offlineHeader.Type);
        var offline = Assert.IsType<Presence>(MessageCodec.Decode(offlineHeader.Type, offlineBody));
        Assert.Equal(aliceLogin.UserId, offline.UserId);
        Assert.False(offline.Online);
    }

    /// <summary>非好友的上下线，B 不应该收到任何帧——广播范围是「好友」，不是「所有登录用户」。</summary>
    [Fact]
    public async Task 非好友上下线_不产生任何推送()
    {
        var store = new FakeUserStore();
        var alice = await RegisterAsync(store, TestAccounts.Number("scope_alice"), "爱丽丝");
        var bob = await RegisterAsync(store, TestAccounts.Number("scope_bob"), "鲍勃");
        var mallory = await RegisterAsync(store, TestAccounts.Number("scope_mallory"), "陌生人");

        var friends = new FakeFriendStore();
        friends.AddFriend(alice.UserId, bob.UserId);      // mallory 谁的好友都不是

        await using var harness = await TestServerHarness.StartAsync(store, friends: friends);

        await using var bobSsl = await harness.ConnectAsync();
        await LoginAsync(bobSsl, harness, TestAccounts.Number("scope_bob"));

        // 陌生人登录再下线，中间不产生任何发给 B 的帧。
        await using (var mallorySsl = await harness.ConnectAsync())
        {
            await LoginAsync(mallorySsl, harness, TestAccounts.Number("scope_mallory"));
        }

        // B 发 PING：如果广播范围写错了，读到的会是 PRESENCE 而不是 PONG。
        await TlsTestClient.SendAsync(bobSsl, new Ping(), harness.Token);
        var (header, body) = await TlsTestClient.ReceiveAsync(bobSsl, harness.Token);
        Assert.Equal(MessageType.Pong, header.Type);
        Assert.IsType<Pong>(MessageCodec.Decode(header.Type, body));
    }

    /// <summary>好友列表的 online 来自真实在线目录：在线好友标 true，非好友根本不出现。</summary>
    [Fact]
    public async Task 好友列表_online与目录一致()
    {
        var store = new FakeUserStore();
        var alice = await RegisterAsync(store, TestAccounts.Number("lst_alice"), "爱丽丝");
        var bob = await RegisterAsync(store, TestAccounts.Number("lst_bob"), "鲍勃");
        var mallory = await RegisterAsync(store, TestAccounts.Number("lst_mallory"), "陌生人");

        var friends = new FakeFriendStore();
        friends.AddFriend(alice.UserId, bob.UserId);

        await using var harness = await TestServerHarness.StartAsync(store, friends: friends);

        await using var bobSsl = await harness.ConnectAsync();
        await LoginAsync(bobSsl, harness, TestAccounts.Number("lst_bob"));

        // 陌生人也在线——它不该出现在 A 的列表里，尽管此刻确实在线。
        await using var mallorySsl = await harness.ConnectAsync();
        await LoginAsync(mallorySsl, harness, TestAccounts.Number("lst_mallory"));

        await using var aliceSsl = await harness.ConnectAsync();
        await LoginAsync(aliceSsl, harness, TestAccounts.Number("lst_alice"));

        await TlsTestClient.SendAsync(aliceSsl, new FriendListReq(), harness.Token);

        var (header, body) = await TlsTestClient.ReceiveAsync(aliceSsl, harness.Token);
        Assert.Equal(MessageType.FriendList, header.Type);

        var list = Assert.IsType<FriendList>(MessageCodec.Decode(header.Type, body));
        var bobItem = Assert.Single(list.Items);
        Assert.Equal(bob.UserId, bobItem.UserId);
        Assert.Equal("鲍勃", bobItem.Nickname);
        Assert.True(bobItem.Online);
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
