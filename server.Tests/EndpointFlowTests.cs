using System.Net.Security;
using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 端点上报与查询的端到端路径：两条真实 TLS 连接，验证"上报的东西能被好友查到、断开后消失"。
/// </summary>
/// <remarks>
/// 处理器单测只能验"给定目录返回什么"，验不了"目录是否真的被会话生命周期驱动"。
/// 尤其断线清理：写错位置或漏掉判等，现象都是"好友查到一个已经没人监听的端点"，
/// 而那时客户端只会表现为连接超时，看不出是服务端没清。
///
/// <para>
/// 本用例的读帧方式刻意容忍干扰帧：A 下线会让 B 收到 <c>PRESENCE(offline)</c>，
/// 与查询应答混在同一条流里。测试不能假设"下一帧就是我想要的"——那是脆弱的根源。
/// </para>
/// </remarks>
public sealed class EndpointFlowTests
{
    private const string Password = "Test#12345";

    [Fact]
    public async Task 上报端点后_好友查得到_断开后查不到()
    {
        var users = new FakeUserStore();
        var friends = new FakeFriendStore();
        var alice = await RegisterAsync(users, TestAccounts.Number("ep_alice"), "爱丽丝");
        var bob = await RegisterAsync(users, TestAccounts.Number("ep_bob"), "鲍勃");
        friends.AddFriend(alice.UserId, bob.UserId);

        await using var harness = await TestServerHarness.StartAsync(users, friends);

        // A 上线并上报端点。指纹用 64 位十六进制占位（真实值由客户端算，服务端只做格式校验）。
        var endpointFingerprint = new string('d', 64);
        var aliceSsl = await harness.ConnectAsync();
        var aliceLogin = await LoginAsync(aliceSsl, harness, TestAccounts.Number("ep_alice"));
        await TlsTestClient.SendAsync(
            aliceSsl,
            new Endpoint((ushort)51234, endpointFingerprint, "10.0.0.7"),
            harness.Token);

        // B 上线后查询：应当拿到 A 的端点，且 IP 是服务端观察到的回环地址（不是自报的 10.0.0.7）。
        await using var bobSsl = await harness.ConnectAsync();
        var bobLogin = await LoginAsync(bobSsl, harness, TestAccounts.Number("ep_bob"));
        Assert.NotEqual(aliceLogin.UserId, bobLogin.UserId);

        var online = await QueryAsync(bobSsl, harness, alice.UserId);
        Assert.True(online.Online);
        Assert.Equal("127.0.0.1", online.Ip);
        Assert.Equal(51234, online.Port);
        Assert.Equal(endpointFingerprint, online.CertFingerprint);

        // 断开 A，等它那条会话的 finally 跑完，再查一次：端点必须跟着消失。
        aliceSsl.Dispose();

        var offline = await QueryUntilOfflineAsync(bobSsl, harness, alice.UserId);
        Assert.False(offline.Online);
        Assert.Null(offline.CertFingerprint);
    }

    /// <summary>发一次查询并读到 <see cref="PeerEndpoint"/>（跳过 PRESENCE 之类的推送）。</summary>
    private static async Task<PeerEndpoint> QueryAsync(SslStream ssl, TestServerHarness harness, string targetId)
    {
        await TlsTestClient.SendAsync(ssl, new PeerQuery(targetId), harness.Token);

        for (var i = 0; i < 20; i++)
        {
            var (header, body) = await TlsTestClient.ReceiveAsync(ssl, harness.Token);
            if (header.Type != MessageType.PeerEndpoint)
            {
                continue;
            }

            return Assert.IsType<PeerEndpoint>(MessageCodec.Decode(header.Type, body));
        }

        throw new Xunit.Sdk.XunitException("连续 20 帧都没等到 PEER_ENDPOINT");
    }

    /// <summary>轮询到端点消失为止。断线是异步的，不能"断开后立刻断言"。</summary>
    private static async Task<PeerEndpoint> QueryUntilOfflineAsync(
        SslStream ssl,
        TestServerHarness harness,
        string targetId)
    {
        PeerEndpoint result = new(targetId, Online: true);

        for (var attempt = 0; attempt < 50; attempt++)
        {
            result = await QueryAsync(ssl, harness, targetId);
            if (!result.Online)
            {
                return result;
            }

            await Task.Delay(50, harness.Token);
        }

        return result;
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
