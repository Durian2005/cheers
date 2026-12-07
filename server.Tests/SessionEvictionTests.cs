using System.Net.Security;
using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 顶号时的在线状态：被顶掉的旧会话退出，**不能**把在线的人广播成离线。
/// </summary>
/// <remarks>
/// 这是 M2 落地在线广播时就存在、但一直没被测到的竞态：
/// 新会话把旧会话 <c>Close()</c> 之后，旧会话的 <c>finally</c> 稍后才跑，
/// 它会照常广播 <c>offline</c>——好友那边刚看到上线，紧接着变灰，人其实还在。
///
/// <para>
/// 修法是把"是否真的下线"绑定到 <see cref="SessionRegistry.Unregister"/> 的返回值上
/// （只有摘掉自己那一条才算），端点清理也挂在同一个判断上。这条用例锁的就是它。
/// </para>
/// </remarks>
public sealed class SessionEvictionTests
{
    private const string Password = "Test#12345";

    [Fact]
    public async Task 顶号后_旧会话退出不广播离线()
    {
        var users = new FakeUserStore();
        var presence = new RecordingPresence();
        await RegisterAsync(users, TestAccounts.Number("evict_alice"), "爱丽丝");

        await using var harness = await TestServerHarness.StartAsync(users, presence: presence);

        var first = await harness.ConnectAsync();
        var firstLogin = await LoginAsync(first, harness, TestAccounts.Number("evict_alice"));

        var second = await harness.ConnectAsync();
        var secondLogin = await LoginAsync(second, harness, TestAccounts.Number("evict_alice"));
        Assert.Equal(firstLogin.UserId, secondLogin.UserId);

        // 等旧连接真的被服务端关掉：能读到断开，说明它那条 finally 已经跑过。
        await WaitUntilClosedAsync(first, harness);

        // 人在线（新会话还在），且全程没有出现过 offline 事件。
        Assert.True(harness.Registry.IsOnline(secondLogin.UserId));
        Assert.DoesNotContain(presence.Events, e => e is { Online: false });

        // 收尾：关掉新连接，此时才应该广播离线。
        second.Dispose();
        await WaitUntilAsync(() => presence.Events.Any(e => !e.Online), "新会话断开后应广播离线");
    }

    /// <summary>对端关闭后，向旧连接发一帧会失败或读到 EOF——用它确认 finally 已经跑过。</summary>
    private static async Task WaitUntilClosedAsync(SslStream ssl, TestServerHarness harness)
    {
        for (var attempt = 0; attempt < 40; attempt++)
        {
            try
            {
                await TlsTestClient.SendAsync(ssl, new Ping(), harness.Token);
                var (header, _) = await TlsTestClient.ReceiveAsync(ssl, harness.Token);
                if (header.Type != MessageType.Pong)
                {
                    return;
                }
            }
            catch (Exception ex) when (ex is IOException or ObjectDisposedException or OperationCanceledException)
            {
                return;
            }

            await Task.Delay(50, harness.Token);
        }
    }

    private static async Task WaitUntilAsync(Func<bool> condition, string message)
    {
        for (var attempt = 0; attempt < 60; attempt++)
        {
            if (condition())
            {
                return;
            }

            await Task.Delay(50);
        }

        Assert.Fail(message);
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

    /// <summary>记录所有广播的假实现。</summary>
    private sealed class RecordingPresence : IPresenceNotifier
    {
        private readonly List<(string UserId, bool Online)> _events = [];
        private readonly object _gate = new();

        public IReadOnlyList<(string UserId, bool Online)> Events
        {
            get
            {
                lock (_gate)
                {
                    return _events.ToArray();
                }
            }
        }

        public ValueTask NotifyAsync(string userId, bool online, CancellationToken cancellationToken)
        {
            lock (_gate)
            {
                _events.Add((userId, online));
            }

            return ValueTask.CompletedTask;
        }
    }
}
