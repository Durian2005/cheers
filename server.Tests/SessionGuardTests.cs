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
        await using var harness = await Harness.StartAsync(new FakeUserStore());
        await using var ssl = await harness.ConnectAsync();

        await SendAsync(ssl, new FriendListReq(), harness.Token);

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
        var stage1 = PasswordHasherTests.DeriveStage1("guard_1", TestPassword);
        _ = await RegisterHandler.HandleAsync(store, new Register("guard_1", stage1, "守卫"));

        await using var harness = await Harness.StartAsync(store);
        await using var ssl = await harness.ConnectAsync();

        await SendAsync(ssl, new Login("guard_1", stage1), harness.Token);
        var (loginHeader, loginBody) = await FrameReader.ReadAsync(ssl, harness.Token);
        Assert.Equal(MessageType.LoginOk, loginHeader.Type);
        Assert.IsType<LoginOk>(MessageCodec.Decode(loginHeader.Type, loginBody));

        // 业务帧（好友列表请求，T2.2 才有处理器）。紧接着发 PING：
        // 若守卫误判，读到的会是 LoginErr 或直接流结束，而不是 PONG。
        await SendAsync(ssl, new FriendListReq(), harness.Token);
        await SendAsync(ssl, new Ping(), harness.Token);

        var (header, body) = await FrameReader.ReadAsync(ssl, harness.Token);
        Assert.Equal(MessageType.Pong, header.Type);
        Assert.IsType<Pong>(MessageCodec.Decode(header.Type, body));
    }

    /// <summary>决策 D5：同账号在新连接上登录，旧连接让位，新连接可用。</summary>
    [Fact]
    public async Task 同账号重复登录_旧连接被断开_新连接可用()
    {
        var store = new FakeUserStore();
        var stage1 = PasswordHasherTests.DeriveStage1("twin_1", TestPassword);
        _ = await RegisterHandler.HandleAsync(store, new Register("twin_1", stage1, "双开"));

        await using var harness = await Harness.StartAsync(store);

        // 第一条连接登录成功。
        await using var first = await harness.ConnectAsync();
        await SendAsync(first, new Login("twin_1", stage1), harness.Token);
        var (firstHeader, _) = await FrameReader.ReadAsync(first, harness.Token);
        Assert.Equal(MessageType.LoginOk, firstHeader.Type);

        // 第二条连接用同一账号登录：它必须成功。
        await using var second = await harness.ConnectAsync();
        await SendAsync(second, new Login("twin_1", stage1), harness.Token);
        var (secondHeader, _) = await FrameReader.ReadAsync(second, harness.Token);
        Assert.Equal(MessageType.LoginOk, secondHeader.Type);

        // 旧连接在后台被关闭：读到流结束即为证据。
        await Assert.ThrowsAsync<EndOfStreamException>(
            async () => await FrameReader.ReadAsync(first, harness.Token));

        // 新连接不受影响。
        await SendAsync(second, new Ping(), harness.Token);
        var (pongHeader, _) = await FrameReader.ReadAsync(second, harness.Token);
        Assert.Equal(MessageType.Pong, pongHeader.Type);
    }

    /// <summary>token 过期后，同一连接上的业务帧应被拒——登录成立过不等于永远成立。</summary>
    [Fact]
    public async Task token过期后业务帧被拒()
    {
        var store = new FakeUserStore();
        var stage1 = PasswordHasherTests.DeriveStage1("expire_1", TestPassword);
        _ = await RegisterHandler.HandleAsync(store, new Register("expire_1", stage1, "过期"));

        // 注入时钟：用 1 分钟的 TTL，再把表往前拨，不靠真的等。
        var now = DateTimeOffset.UtcNow;
        var issuer = new TokenIssuer(TimeSpan.FromMinutes(1), 10, () => now);

        await using var harness = await Harness.StartAsync(store, issuer: issuer);
        await using var ssl = await harness.ConnectAsync();

        await SendAsync(ssl, new Login("expire_1", stage1), harness.Token);
        var (loginHeader, _) = await FrameReader.ReadAsync(ssl, harness.Token);
        Assert.Equal(MessageType.LoginOk, loginHeader.Type);

        now = now.AddMinutes(2);

        await SendAsync(ssl, new FriendListReq(), harness.Token);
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
        var searcherStage1 = PasswordHasherTests.DeriveStage1("searcher_1", TestPassword);
        _ = await RegisterHandler.HandleAsync(store, new Register("searcher_1", searcherStage1, "搜索者"));
        _ = await RegisterHandler.HandleAsync(store, new Register(
            "search_target_1", PasswordHasherTests.DeriveStage1("search_target_1", TestPassword), "被搜到的人"));

        await using var harness = await Harness.StartAsync(store, friendStore: new FakeFriendStore());
        await using var ssl = await harness.ConnectAsync();

        await SendAsync(ssl, new Login("searcher_1", searcherStage1), harness.Token);
        var (loginHeader, _) = await FrameReader.ReadAsync(ssl, harness.Token);
        Assert.Equal(MessageType.LoginOk, loginHeader.Type);

        await SendAsync(ssl, new FriendSearch("search_target"), harness.Token);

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
        var stage1 = PasswordHasherTests.DeriveStage1("presence_1", TestPassword);
        _ = await RegisterHandler.HandleAsync(store, new Register("presence_1", stage1, "在线"));

        var registry = new SessionRegistry();
        await using var harness = await Harness.StartAsync(store, registry);

        string userId;
        await using (var ssl = await harness.ConnectAsync())
        {
            await SendAsync(ssl, new Login("presence_1", stage1), harness.Token);
            var (header, body) = await FrameReader.ReadAsync(ssl, harness.Token);
            Assert.Equal(MessageType.LoginOk, header.Type);
            userId = Assert.IsType<LoginOk>(MessageCodec.Decode(header.Type, body)).UserId;

            Assert.True(registry.IsOnline(userId));
        }

        // 断开是异步收尾：给会话一点时间跑完 finally。
        await WaitUntilAsync(() => !registry.IsOnline(userId), TimeSpan.FromSeconds(5));
        Assert.False(registry.IsOnline(userId));
    }

    /// <summary>把一条消息按协议帧格式写出去。</summary>
    private static async Task SendAsync(Stream stream, IMessage message, CancellationToken cancellationToken)
    {
        var body = MessageCodec.Encode(message);
        await FrameWriter.WriteAsync(
            stream,
            FrameHeader.Create(message.Type, (uint)body.Length),
            body,
            cancellationToken);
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

    /// <summary>
    /// 一个跑在回环临时端口上的服务端，外加它自己的身份、在线目录与取消源。
    /// </summary>
    /// <remarks>
    /// 每个用例一份独立实例：在线目录是进程级单例，共享会让「谁在线」在用例之间串味。
    /// </remarks>
    private sealed class Harness : IAsyncDisposable
    {
        private readonly TlsServer _server;
        private readonly CancellationTokenSource _cts;
        private readonly Task _run;
        private readonly string _directory;

        private Harness(
            TlsServer server,
            CancellationTokenSource cts,
            Task run,
            string directory,
            string fingerprint,
            SessionRegistry registry)
        {
            _server = server;
            _cts = cts;
            _run = run;
            _directory = directory;
            Fingerprint = fingerprint;
            Registry = registry;
        }

        public string Fingerprint { get; }

        public SessionRegistry Registry { get; }

        public CancellationToken Token => _cts.Token;

        public static Task<Harness> StartAsync(
            IUserStore store,
            SessionRegistry? registry = null,
            IPresenceNotifier? presence = null,
            TokenIssuer? issuer = null,
            IFriendStore? friendStore = null)
        {
            var directory = TlsTestClient.NewTempDirectory();
            var identity = Identity.LoadOrCreate(directory);
            var effectiveRegistry = registry ?? new SessionRegistry();

            var server = new TlsServer(
                IPAddress.Loopback,
                0,
                identity.LoadCertificateWithPrivateKey(),
                store,
                friendStore ?? new FakeFriendStore(),
                issuer ?? new TokenIssuer(),
                effectiveRegistry,
                presence ?? NullPresenceNotifier.Instance);
            server.Start();

            var cts = new CancellationTokenSource(TimeSpan.FromSeconds(15));
            var run = server.RunAsync(cts.Token);

            return Task.FromResult(new Harness(server, cts, run, directory, identity.Fingerprint, effectiveRegistry));
        }

        public Task<SslStream> ConnectAsync() => TlsTestClient.ConnectAsync(_server.Port, Fingerprint, _cts.Token);

        public async ValueTask DisposeAsync()
        {
            _cts.Cancel();
            try
            {
                await _run;
            }
            catch (OperationCanceledException)
            {
                // 正常停止。
            }

            await _server.DisposeAsync();
            _cts.Dispose();
            TlsTestClient.DeleteQuietly(_directory);
        }
    }
}
