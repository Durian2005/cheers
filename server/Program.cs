using System.Net;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using MongoDB.Bson;
using MongoDB.Driver;
using Peerline.Server.Db;
using Peerline.Server.Security;

namespace Peerline.Server;

/// <summary>
/// 信令服务端进程入口：解析监听地址、加载身份、启动 TLS 监听。
/// </summary>
/// <remarks>
/// 连接接入与帧处理在 <see cref="TlsServer"/> 与 <see cref="Session"/> 里；
/// 服务端不接触消息正文（ADR-002），这里不需要、也不允许出现任何消息内容处理。
/// </remarks>
internal static class Program
{
    /// <summary>默认监听所有网卡的 9000 端口，可用环境变量 PEERLINE_BIND 覆盖。</summary>
    private const string DefaultBind = "0.0.0.0:9000";

    private static async Task<int> Main()
    {
        // 日志要能重定向到文件、也能在 CI 里看：统一 UTF-8，避免中文按 GBK 落到日志后变乱码。
        Console.OutputEncoding = Encoding.UTF8;

        var bind = Environment.GetEnvironmentVariable("PEERLINE_BIND") ?? DefaultBind;
        if (!TryParseBind(bind, out var address, out var port))
        {
            // 端口都没解析出来，日志名只能退回通用名；这一步要在写错误之前，
            // 否则「配置非法」这条最需要被看到的消息反而只留在看不见的控制台里。
            ServerLog.Attach(0);
            Console.Error.WriteLine($"[cheers] 监听地址非法：{bind}（期望 ip:port，例如 0.0.0.0:9000）");
            return 2;
        }

        // 端口确定后立刻挂日志文件：后续任何失败（身份不可用、库不可达、绑定失败）都要落盘。
        ServerLog.Attach(port);
        if (ServerLog.LogFile is { } logFile)
        {
            Console.WriteLine($"[cheers] 日志 {logFile}");
        }

        // 身份是 TLS 的根：先加载再开端口，证书坏了就别假装能提供服务。
        Identity identity;
        X509Certificate2 certificate;
        try
        {
            identity = Identity.LoadOrCreate(Identity.DefaultDirectory);
            certificate = identity.LoadCertificateWithPrivateKey();
        }
        catch (IdentityException ex)
        {
            Console.Error.WriteLine($"[cheers] 身份不可用：{ex.Message}");
            return 1;
        }

        // M1 起账号数据落库：连接是惰性的，构造不抛错；启动时探一次只为日志可观测——
        // 库不可达不阻止服务起来（心跳等无库功能照常），注册/登录会在处理时报错。
        using var database = new Database();
        using var cts = new CancellationTokenSource();
        Console.CancelKeyPress += (_, e) =>
        {
            e.Cancel = true;
            cts.Cancel();
        };

        var mongoReachable = await ProbeMongoAsync(database);
        if (mongoReachable)
        {
            await EnsureSchemaAsync(database);
        }

        // 后台探活只在状态翻转时打一行日志：运维能从 server-<port>.log 直接看出「库挂了多久、何时恢复」，
        // 而不是靠客户端报超时来猜。10s 周期 + 3s 探针超时，不会把库压出额外负载。
        _ = MonitorMongoAsync(database, mongoReachable, cts.Token);

        // 好友关系与在线目录要被多处共享：会话处理好友请求、在线广播查好友表，
        // 各建一份实例会让「谁是谁的好友」「谁在线」两处读到不同结果。
        var userStore = new MongoUserStore(database.ServerDb);
        var friendStore = new MongoFriendStore(database.ServerDb);
        var registry = new SessionRegistry();

        await using var server = new TlsServer(
            address,
            port,
            certificate,
            userStore,
            friendStore,
            new TokenIssuer(),
            registry,
            // T2.5 起换成真实现：上/下线只通知好友，而不是空转。
            new FriendPresenceNotifier(friendStore, registry));
        server.Start();
        Console.WriteLine($"[cheers] 监听 {address}:{server.Port}");
        Console.WriteLine($"server fingerprint = {identity.Fingerprint}");

        // Ctrl+C 走正常退出路径：取消后 accept 退出，连接与证书按序释放，而不是硬杀进程。
        await server.RunAsync(cts.Token).ConfigureAwait(false);

        Console.WriteLine("[cheers] 已停止");
        return 0;
    }

    /// <summary>启动时对库做一次 ping，只产出日志，不决定进程生死；返回库当前是否可达。</summary>
    private static async Task<bool> ProbeMongoAsync(Database database)
    {
        try
        {
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(3));
            await database.ServerDb.RunCommandAsync(
                new BsonDocumentCommand<BsonDocument>(new BsonDocument("ping", 1)),
                cancellationToken: timeout.Token).ConfigureAwait(false);
            Console.WriteLine("[cheers] MongoDB 可达");
            return true;
        }
        catch (Exception ex)
        {
            Console.Error.WriteLine(
                $"[cheers] 警告：MongoDB 不可达（{ex.GetType().Name}），注册/登录与好友存储操作暂不可用（回 1008）");
            return false;
        }
    }

    /// <summary>
    /// 把服务端库索引对齐到 <see cref="MongoSchema"/> 的定义。失败只留痕不拦启动：
    /// 心跳等无库功能照常，但「唯一索引兜底失效」这件事必须能从日志里看出来。
    /// </summary>
    private static async Task EnsureSchemaAsync(Database database)
    {
        try
        {
            await MongoSchema.EnsureIndexesAsync(database.ServerDb).ConfigureAwait(false);
            Console.WriteLine("[cheers] 库索引已对齐");
        }
        catch (Exception ex)
        {
            Console.Error.WriteLine(
                $"[cheers] 警告：库索引对齐失败（{ex.GetType().Name}：{ex.Message}）——唯一索引的并发兜底可能暂不生效");
        }
    }

    /// <summary>周期性探活 MongoDB，仅在「可达 ↔ 不可达」状态翻转时记日志，供事后追溯故障窗口。</summary>
    private static async Task MonitorMongoAsync(Database database, bool reachable, CancellationToken stopToken)
    {
        while (!stopToken.IsCancellationRequested)
        {
            try
            {
                await Task.Delay(TimeSpan.FromSeconds(10), stopToken).ConfigureAwait(false);
            }
            catch (OperationCanceledException)
            {
                return;
            }

            var nowReachable = false;
            try
            {
                using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(3));
                await database.ServerDb.RunCommandAsync(
                    new BsonDocumentCommand<BsonDocument>(new BsonDocument("ping", 1)),
                    cancellationToken: timeout.Token).ConfigureAwait(false);
                nowReachable = true;
            }
            catch (OperationCanceledException) when (stopToken.IsCancellationRequested)
            {
                return;
            }
            catch (Exception) when (!stopToken.IsCancellationRequested)
            {
                nowReachable = false;
            }

            if (nowReachable != reachable)
            {
                reachable = nowReachable;
                if (reachable)
                {
                    Console.WriteLine("[cheers] MongoDB 已恢复可达，存储类请求恢复处理");
                    // 启动时库不可达就错过了建索引：恢复时补一次，幂等。
                    await EnsureSchemaAsync(database).ConfigureAwait(false);
                }
                else
                {
                    Console.Error.WriteLine("[cheers] MongoDB 转为不可达，存储类请求开始返回 1008");
                }
            }
        }
    }

    /// <summary>
    /// 解析 <c>ip:port</c>。只接受字面量 IP，不做 DNS 解析 —— 绑定点配错时立刻暴露，
    /// 而不是让进程因为主机名解析失败卡住。
    /// </summary>
    private static bool TryParseBind(string value, out IPAddress address, out int port)
    {
        address = IPAddress.Any;
        port = 0;

        var separator = value.LastIndexOf(':');
        if (separator <= 0 || separator == value.Length - 1)
        {
            return false;
        }

        if (!IPAddress.TryParse(value[..separator], out var parsedAddress))
        {
            return false;
        }

        if (!int.TryParse(value[(separator + 1)..], out var parsedPort) || parsedPort is < 1 or > 65535)
        {
            return false;
        }

        address = parsedAddress;
        port = parsedPort;
        return true;
    }
}
