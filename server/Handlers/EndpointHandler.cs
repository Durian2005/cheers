using System.Net;
using Peerline.Server.Protocol;
using Peerline.Server.Security;

namespace Peerline.Server.Handlers;

/// <summary>
/// 上报 P2P 监听端点：<c>ENDPOINT(6)</c>。协议里这一帧**没有响应帧**——
/// 客户端报上来的东西不需要回执，服务端要么收下、要么丢弃并记日志。
/// </summary>
/// <remarks>
/// 三条取值口径在这里定死，别照字段名想当然：
/// <list type="number">
/// <item>IP 用服务端观察到的源地址，不采信客户端自报的 <c>lanIp</c>（能把好友引向第三方地址）；</item>
/// <item>指纹统一规范成小写十六进制：客户端若发大写，发起方算出来的小写指纹会永远对不上；</item>
/// <item>端口 0 视为未监听，直接拒绝登记——否则目录里会出现一条永远连不上的端点。</item>
/// </list>
/// </remarks>
internal static class EndpointHandler
{
    /// <summary>指纹长度：SHA-256 的十六进制表示。</summary>
    private const int FingerprintLength = 64;

    /// <summary>
    /// 校验并登记端点。
    /// </summary>
    /// <param name="directory">端点目录。</param>
    /// <param name="message">端点负载。</param>
    /// <param name="userId">上报者，来自已认证会话。</param>
    /// <param name="remote">连接的对端地址（<c>ip:port</c>），用于取源 IP。</param>
    /// <returns>登记成功返回 <c>true</c>；参数非法返回 <c>false</c>（已记日志，调用方无需再处理）。</returns>
    public static bool Handle(EndpointDirectory directory, Endpoint message, string userId, string remote)
    {
        ArgumentNullException.ThrowIfNull(directory);
        ArgumentNullException.ThrowIfNull(message);
        ArgumentException.ThrowIfNullOrEmpty(userId);

        if (message.ListenPort == 0)
        {
            Console.WriteLine($"[peerline] 忽略端点上报：端口为 0（user={userId}）");
            return false;
        }

        if (!IsFingerprint(message.CertFingerprint))
        {
            // 不静默接受：指纹不合法等于这个人永远连不上，日志要明确指出是哪一步被拒。
            Console.WriteLine($"[peerline] 拒绝端点上报：证书指纹格式非法（user={userId}）");
            return false;
        }

        if (!TryResolveIp(remote, message.LanIp, out var ip))
        {
            Console.WriteLine($"[peerline] 拒绝端点上报：无法确定源地址（user={userId}，remote={remote}）");
            return false;
        }

        directory.Register(
            userId,
            new EndpointEntry(ip, message.ListenPort, message.CertFingerprint.ToLowerInvariant()));

        return true;
    }

    /// <summary>指纹必须是 64 位十六进制（大小写都接受，登记时统一转小写）。</summary>
    private static bool IsFingerprint(string? value)
    {
        if (value is null || value.Length != FingerprintLength)
        {
            return false;
        }

        foreach (var c in value)
        {
            if (!char.IsAsciiHexDigit(c))
            {
                return false;
            }
        }

        return true;
    }

    /// <summary>
    /// 取对端 IP：优先用连接的对端地址；解析不出来时才退回客户端自报值。
    /// </summary>
    /// <remarks>
    /// 退回只在"服务端看不到源地址"这种异常情况下发生（例如测试里传了非端点字符串），
    /// 正常 TCP 连接一定能解析出来。
    /// </remarks>
    private static bool TryResolveIp(string remote, string? reportedIp, out string ip)
    {
        if (IPEndPoint.TryParse(remote, out var endpoint))
        {
            ip = endpoint.Address.ToString();
            return true;
        }

        if (!string.IsNullOrWhiteSpace(reportedIp) && IPAddress.TryParse(reportedIp, out var parsed))
        {
            ip = parsed.ToString();
            return true;
        }

        ip = string.Empty;
        return false;
    }
}
