using System.Net;
using System.Net.Sockets;
using System.Text;
using Peerline.Server.Security;

namespace Peerline.Server;

/// <summary>
/// 信令服务端进程入口：解析监听地址，接受 TCP 连接。
/// </summary>
/// <remarks>
/// 当前是 M0/T0.1 的最小骨架：只验证「进程能起、端口能 accept」。
/// T0.6 会在 accept 之后套上 SslStream，并把连接交给按帧读写的会话循环。
/// 服务端不接触消息正文（ADR-002），因此这里不需要、也不允许出现任何消息内容处理。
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
            Console.Error.WriteLine($"[peerline] 监听地址非法：{bind}（期望 ip:port，例如 0.0.0.0:9000）");
            return 2;
        }

        // 身份是 TLS 的根：先加载再开端口，证书坏了就别假装能提供服务。
        Identity identity;
        try
        {
            identity = Identity.LoadOrCreate(Identity.DefaultDirectory);
        }
        catch (IdentityException ex)
        {
            Console.Error.WriteLine($"[peerline] 身份不可用：{ex.Message}");
            return 1;
        }

        using var listener = new TcpListener(address, port);
        listener.Start();
        Console.WriteLine($"[peerline] 监听 {address}:{port}");
        Console.WriteLine($"server fingerprint = {identity.Fingerprint}");

        // Ctrl+C 走正常退出路径：关掉 listener 让 AcceptTcpClientAsync 抛取消，而不是硬杀进程。
        using var cts = new CancellationTokenSource();
        Console.CancelKeyPress += (_, e) =>
        {
            e.Cancel = true;
            cts.Cancel();
        };

        try
        {
            while (!cts.IsCancellationRequested)
            {
                var client = await listener.AcceptTcpClientAsync(cts.Token).ConfigureAwait(false);
                Console.WriteLine($"[peerline] 连接建立：{client.Client.RemoteEndPoint}（T0.1 只验证可达）");
                client.Dispose();
            }
        }
        catch (OperationCanceledException)
        {
            // 正常停止。
        }

        Console.WriteLine("[peerline] 已停止");
        return 0;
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
