using System.Net.Security;
using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 资料更新的端到端：本人收到 <c>PROFILE_UPDATED</c>、在线好友收到 <c>FRIEND_PROFILE</c>、
/// 非好友与离线好友收不到推送。
/// </summary>
/// <remarks>
/// 推送**范围**比时序更值得钉：如果实现成了广播给所有在线会话，「我改个昵称」就变成了
/// 向陌生人泄露身份变更——和在线状态广播（T2.5）是同一类错误，所以用例结构也照抄它。
/// 离线好友的路径单独验证：不推送 ≠ 拿不到，下次 <c>FRIEND_LIST</c> 必须是新值。
/// </remarks>
public sealed class ProfileFlowTests
{
    private const string Password = "Test#12345";

    [Fact]
    public async Task 改资料_本人收到71_在线好友收到66()
    {
        var store = new FakeUserStore();
        var alice = await RegisterAsync(store, TestAccounts.Number("prf_alice"), "爱丽丝");
        var bob = await RegisterAsync(store, TestAccounts.Number("prf_bob"), "鲍勃");

        var friends = new FakeFriendStore();
        friends.AddFriend(alice.UserId, bob.UserId);

        await using var harness = await TestServerHarness.StartAsync(store, friends: friends);

        await using var bobSsl = await harness.ConnectAsync();
        await LoginAsync(bobSsl, harness, TestAccounts.Number("prf_bob"));

        await using var aliceSsl = await harness.ConnectAsync();
        await LoginAsync(aliceSsl, harness, TestAccounts.Number("prf_alice"));

        // A 登录会让 B 收到 PRESENCE{A, true}，先消费掉，别让它顶掉后面要断言的 FRIEND_PROFILE。
        var (presenceHeader, _) = await TlsTestClient.ReceiveAsync(bobSsl, harness.Token);
        Assert.Equal(MessageType.Presence, presenceHeader.Type);

        await TlsTestClient.SendAsync(
            aliceSsl,
            new ProfileUpdate(Nickname: "爱丽丝二号", Signature: "新签名"),
            harness.Token);

        // 本人先收到 71：落库后的完整资料（没改的头像也要带上）。
        var (selfHeader, selfBody) = await TlsTestClient.ReceiveAsync(aliceSsl, harness.Token);
        Assert.Equal(MessageType.ProfileUpdated, selfHeader.Type);
        var self = Assert.IsType<ProfileUpdated>(MessageCodec.Decode(selfHeader.Type, selfBody));
        Assert.True(self.Ok);
        Assert.NotNull(self.User);
        Assert.Equal("爱丽丝二号", self.User!.Nickname);
        Assert.Equal("新签名", self.User.Signature);
        Assert.Null(self.User.Avatar); // 没改的字段保持原值（注册阶段为空）

        // 在线好友收到 66。
        var (peerHeader, peerBody) = await TlsTestClient.ReceiveAsync(bobSsl, harness.Token);
        Assert.Equal(MessageType.FriendProfile, peerHeader.Type);
        var profile = Assert.IsType<FriendProfile>(MessageCodec.Decode(peerHeader.Type, peerBody));
        Assert.Equal(alice.UserId, profile.UserId);
        Assert.Equal("爱丽丝二号", profile.Nickname);
        Assert.Equal("新签名", profile.Signature);
    }

    [Fact]
    public async Task 非好友在线_不收到资料推送()
    {
        var store = new FakeUserStore();
        var alice = await RegisterAsync(store, TestAccounts.Number("prf2_alice"), "爱丽丝");
        var mallory = await RegisterAsync(store, TestAccounts.Number("prf2_mallory"), "陌生人");

        // mallory 谁的好友都不是。
        var friends = new FakeFriendStore();

        await using var harness = await TestServerHarness.StartAsync(store, friends: friends);

        await using var mallorySsl = await harness.ConnectAsync();
        await LoginAsync(mallorySsl, harness, TestAccounts.Number("prf2_mallory"));

        await using var aliceSsl = await harness.ConnectAsync();
        await LoginAsync(aliceSsl, harness, TestAccounts.Number("prf2_alice"));

        await TlsTestClient.SendAsync(
            aliceSsl,
            new ProfileUpdate(Nickname: "爱丽丝二号"),
            harness.Token);

        // mallory 发 PING：如果推送范围写错成了全量广播，读到的会是 FRIEND_PROFILE 而不是 PONG。
        await TlsTestClient.SendAsync(mallorySsl, new Ping(), harness.Token);
        var (header, body) = await TlsTestClient.ReceiveAsync(mallorySsl, harness.Token);
        Assert.Equal(MessageType.Pong, header.Type);
    }

    [Fact]
    public async Task 好友离线_不推送但上线后拉到新值()
    {
        var store = new FakeUserStore();
        var alice = await RegisterAsync(store, TestAccounts.Number("prf3_alice"), "爱丽丝");
        var bob = await RegisterAsync(store, TestAccounts.Number("prf3_bob"), "鲍勃");

        var friends = new FakeFriendStore();
        friends.AddFriend(alice.UserId, bob.UserId);

        await using var harness = await TestServerHarness.StartAsync(store, friends: friends);

        // 只有 A 在线，B 离线：保存必须成功（推送失败不该影响本人）。
        await using var aliceSsl = await harness.ConnectAsync();
        await LoginAsync(aliceSsl, harness, TestAccounts.Number("prf3_alice"));

        await TlsTestClient.SendAsync(aliceSsl, new ProfileUpdate(Nickname: "爱丽丝二号"), harness.Token);

        var (selfHeader, selfBody) = await TlsTestClient.ReceiveAsync(aliceSsl, harness.Token);
        Assert.Equal(MessageType.ProfileUpdated, selfHeader.Type);
        Assert.True(Assert.IsType<ProfileUpdated>(MessageCodec.Decode(selfHeader.Type, selfBody)).Ok);

        // B 上线拉列表：不推送 ≠ 拿不到，昵称必须是新值。
        await using var bobSsl = await harness.ConnectAsync();
        await LoginAsync(bobSsl, harness, TestAccounts.Number("prf3_bob"));

        await TlsTestClient.SendAsync(bobSsl, new FriendListReq(), harness.Token);
        var (listHeader, listBody) = await TlsTestClient.ReceiveAsync(bobSsl, harness.Token);
        Assert.Equal(MessageType.FriendList, listHeader.Type);

        var list = Assert.IsType<FriendList>(MessageCodec.Decode(listHeader.Type, listBody));
        var aliceItem = Assert.Single(list.Items);
        Assert.Equal(alice.UserId, aliceItem.UserId);
        Assert.Equal("爱丽丝二号", aliceItem.Nickname);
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
