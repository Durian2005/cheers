using System.Net;
using System.Net.Security;
using Peerline.Server.Db;
using Peerline.Server.Security;

namespace Peerline.Server.Tests;

/// <summary>
/// 跑在回环临时端口上的真实服务端，自带身份、在线目录与取消源。
/// </summary>
/// <remarks>
/// 每个用例一份独立实例：在线目录是进程级单例，共享会让「谁在线」在用例之间串味。
/// 身份目录也是独立的（<see cref="TlsTestClient.NewTempDirectory"/>），用完删干净。
///
/// <para>
/// 抽成共享类是因为「会话守卫」与「好友申请推送」两组用例都要起服务端；
/// 各写一份的话，取消与清理的顺序迟早有一份写歪，症状是测试间偶发端口占用。
/// </para>
/// </remarks>
internal sealed class TestServerHarness : IAsyncDisposable
{
    private readonly TlsServer _server;
    private readonly CancellationTokenSource _cts;
    private readonly Task _run;
    private readonly string _directory;

    private TestServerHarness(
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

    /// <summary>服务端证书指纹，客户端连接时用它校验。</summary>
    public string Fingerprint { get; }

    /// <summary>本实例的在线目录，测试可直接断言。</summary>
    public SessionRegistry Registry { get; }

    /// <summary>本实例的统一取消令牌。</summary>
    public CancellationToken Token => _cts.Token;

    /// <summary>起一个服务端。除 <paramref name="store"/> 外都可缺省。</summary>
    /// <remarks>
    /// 在线广播缺省用真实现（<see cref="FriendPresenceNotifier"/>）：T2.5 之后所有涉及
    /// 好友关系的用例都依赖「上线通知好友」这个行为，默认 Null 的话每个用例都得显式传一遍，
    /// 而漏传的那一个只会安静地收不到推送——正是最难受的那种假绿。
    /// </remarks>
    public static Task<TestServerHarness> StartAsync(
        IUserStore store,
        IFriendStore? friends = null,
        SessionRegistry? registry = null,
        IPresenceNotifier? presence = null,
        TokenIssuer? issuer = null)
    {
        var directory = TlsTestClient.NewTempDirectory();
        var identity = Identity.LoadOrCreate(directory);
        var effectiveRegistry = registry ?? new SessionRegistry();
        var effectiveFriends = friends ?? new FakeFriendStore();

        var server = new TlsServer(
            IPAddress.Loopback,
            0,
            identity.LoadCertificateWithPrivateKey(),
            store,
            effectiveFriends,
            issuer ?? new TokenIssuer(),
            effectiveRegistry,
            presence ?? new FriendPresenceNotifier(effectiveFriends, effectiveRegistry));
        server.Start();

        var cts = new CancellationTokenSource(TimeSpan.FromSeconds(15));
        var run = server.RunAsync(cts.Token);

        return Task.FromResult(new TestServerHarness(
            server,
            cts,
            run,
            directory,
            identity.Fingerprint,
            effectiveRegistry));
    }

    /// <summary>新建一条到本服务端的 TLS 连接。</summary>
    public Task<SslStream> ConnectAsync() => TlsTestClient.ConnectAsync(_server.Port, Fingerprint, _cts.Token);

    /// <inheritdoc/>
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
