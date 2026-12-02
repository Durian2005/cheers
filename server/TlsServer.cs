using System.Net;
using System.Net.Security;
using System.Net.Sockets;
using System.Security.Authentication;
using System.Security.Cryptography.X509Certificates;
using Peerline.Server.Db;
using Peerline.Server.Security;

namespace Peerline.Server;

/// <summary>
/// 控制通道的 TLS 监听：接受连接、完成握手，然后把已加密的流交给 <see cref="Session"/>。
/// </summary>
/// <remarks>
/// 单独成类而不是写在 <c>Program</c> 里，是为了让测试能把服务端起在回环的临时端口上，
/// 用真实 TLS 客户端跑一遍「握手 → PING → PONG」，而不是只测帧编解码。
/// </remarks>
internal sealed class TlsServer : IAsyncDisposable
{
    private readonly TcpListener _listener;
    private readonly X509Certificate2 _certificate;
    private readonly IUserStore _userStore;
    private readonly IFriendStore _friendStore;
    private readonly TokenIssuer _tokenIssuer;
    private readonly SessionRegistry _registry;
    private readonly IPresenceNotifier _presence;
    private readonly EndpointDirectory _directory;
    private readonly CancellationTokenSource _shutdown = new();

    public TlsServer(
        IPAddress address,
        int port,
        X509Certificate2 certificate,
        IUserStore userStore,
        IFriendStore friendStore,
        TokenIssuer tokenIssuer,
        SessionRegistry? registry = null,
        IPresenceNotifier? presence = null,
        EndpointDirectory? directory = null)
    {
        _listener = new TcpListener(address, port);
        _certificate = certificate;
        _userStore = userStore;
        _friendStore = friendStore;
        _tokenIssuer = tokenIssuer;
        // 缺省时各自建一份：单元/集成测试只关心单连接行为，不需要显式传；
        // 线上由 Program 注入同一份实例，全进程共用一个在线目录。
        _registry = registry ?? new SessionRegistry();
        _presence = presence ?? NullPresenceNotifier.Instance;
        _directory = directory ?? new EndpointDirectory();
    }

    /// <summary>实际监听端口。构造时传 0 可让系统分配，测试用它取真实端口。</summary>
    public int Port => ((IPEndPoint)_listener.LocalEndpoint).Port;

    /// <summary>开始监听。必须在 <see cref="RunAsync"/> 之前调用。</summary>
    public void Start() => _listener.Start();

    /// <summary>接受连接直到取消。单个连接的失败只影响它自己。</summary>
    public async Task RunAsync(CancellationToken cancellationToken)
    {
        using var linked = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken, _shutdown.Token);

        try
        {
            while (!linked.IsCancellationRequested)
            {
                var client = await _listener.AcceptTcpClientAsync(linked.Token).ConfigureAwait(false);

                // 每个连接一个独立任务；内部已捕获所有异常，不会把进程带走。
                _ = HandleClientAsync(client, linked.Token);
            }
        }
        catch (OperationCanceledException)
        {
            // 正常停止。
        }
        catch (ObjectDisposedException)
        {
            // listener.Stop() 与 accept 的竞态，同样属于正常停止。
        }
        finally
        {
            _listener.Stop();
        }
    }

    public ValueTask DisposeAsync()
    {
        _shutdown.Cancel();
        _listener.Stop();
        _certificate.Dispose();
        _shutdown.Dispose();
        return ValueTask.CompletedTask;
    }

    private async Task HandleClientAsync(TcpClient client, CancellationToken cancellationToken)
    {
        var remote = client.Client.RemoteEndPoint?.ToString() ?? "unknown";

        try
        {
            using (client)
            {
                await using var ssl = new SslStream(
                    client.GetStream(),
                    leaveInnerStreamOpen: false,
                    userCertificateValidationCallback: ValidateClientCertificate);

                await ssl.AuthenticateAsServerAsync(
                    new SslServerAuthenticationOptions
                    {
                        ServerCertificate = _certificate,
                        ClientCertificateRequired = false,
                        EnabledSslProtocols = SslProtocols.Tls12 | SslProtocols.Tls13,
                    },
                    cancellationToken).ConfigureAwait(false);

                Console.WriteLine($"[peerline] TLS 握手完成：{remote}");

                using var session = new Session(
                    ssl, remote, _userStore, _tokenIssuer, _friendStore, _registry, _presence, _directory);
                await session.RunAsync(cancellationToken).ConfigureAwait(false);
            }
        }
        catch (OperationCanceledException)
        {
            // 进程退出。
        }
        catch (AuthenticationException ex)
        {
            // 端口暴露在网络上，扫描器会一直打：握手失败只记日志，绝不能让整个服务端退出。
            Console.WriteLine($"[peerline] TLS 握手失败：{remote}：{ex.Message}");
        }
        catch (IOException)
        {
            // 对端在握手中途断开。
        }
        catch (Exception ex)
        {
            // 兜底：单个连接的任何意外都不应该影响其它连接。
            Console.WriteLine($"[peerline] 连接异常：{remote}：{ex.Message}");
        }
    }

    /// <summary>
    /// 客户端证书校验回调。**M0 阶段固定返回 true，是全项目唯一允许跳过证书校验的位置。**
    /// </summary>
    /// <remarks>
    /// 当前只做单向认证：客户端校验服务端的指纹，服务端暂不校验客户端。
    /// 被动方（TLS 服务端角色）如何确认「连我的人是谁」是协议 §7 的待决项，
    /// M3 前必须解决（倾向握手后取指纹经控制通道反查归属）；在解决之前不引入 mTLS。
    /// 删掉这个注释会让它看起来像疏漏而不是决策。
    /// </remarks>
    private static bool ValidateClientCertificate(
        object sender,
        X509Certificate? certificate,
        X509Chain? chain,
        SslPolicyErrors errors) => true;
}
