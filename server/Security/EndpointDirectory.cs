using System.Collections.Concurrent;
using System.Diagnostics.CodeAnalysis;

namespace Peerline.Server.Security;

/// <summary>一条已上报的 P2P 端点。<paramref name="Ip"/> 是服务端**观察到的**源地址。</summary>
/// <param name="Ip">服务端看到的对端 IP；不用客户端自报的 lanIp（见 <see cref="EndpointDirectory"/> 注释）。</param>
/// <param name="Port">客户端 P2P 监听端口。</param>
/// <param name="CertFingerprint">客户端证书 DER 的 SHA-256，小写十六进制，64 字符。</param>
internal sealed record EndpointEntry(string Ip, ushort Port, string CertFingerprint);

/// <summary>
/// P2P 端点目录：双向索引，<c>userId → 端点</c> 与 <c>certFingerprint → userId</c>。
/// </summary>
/// <remarks>
/// 正向索引服务「我要连谁」（<c>PEER_ENDPOINT</c>），反向索引服务「连我的是谁」
/// （<c>PEER_IDENTIFY</c>，协议 §7.2）。**两者必须在同一次写操作里增删**：
/// 只更新正向索引的话，反查会永远返回空，而现象是"好友连不上"——排查成本极高。
/// 所以不暴露两个独立方法给调用方分别调用，只暴露 <see cref="Register"/> / <see cref="Remove"/>。
///
/// <para>
/// IP 用服务端观察到的源地址，不采信客户端自报的 <c>lanIp</c>：自报值能把好友引向第三方地址
/// （指纹校验最终会拦下，但那是一次白连 + 一个看不懂的错误）。协议字段保留，只是取值口径在此定死。
/// </para>
///
/// <para>
/// 运行时真源就是这张内存表。登录/断线时增删，写操作用锁串行化（不是热点），
/// 读走无锁字典（好友列表会按好友数逐个查在线状态，那条路径不能排队）。
/// </para>
/// </remarks>
internal sealed class EndpointDirectory
{
    private readonly ConcurrentDictionary<string, EndpointEntry> _byUser = new(StringComparer.Ordinal);
    private readonly ConcurrentDictionary<string, string> _byFingerprint = new(StringComparer.Ordinal);
    private readonly object _gate = new();

    /// <summary>已登记的端点数，用于测试断言"没有残留"。</summary>
    public int UserCount => _byUser.Count;

    /// <summary>反向索引的条目数。健康状态下必须与 <see cref="UserCount"/> 相等。</summary>
    public int FingerprintCount => _byFingerprint.Count;

    /// <summary>
    /// 登记（或更新）一个用户的端点。
    /// </summary>
    /// <remarks>
    /// 换证书重连时旧指纹必须被摘掉，否则那个指纹会一直指向本用户，
    /// 让别人用一张已废弃的证书也能通过反查。
    /// </remarks>
    public void Register(string userId, EndpointEntry entry)
    {
        ArgumentException.ThrowIfNullOrEmpty(userId);
        ArgumentNullException.ThrowIfNull(entry);

        lock (_gate)
        {
            // 先摘旧的：只摘仍然指向本用户的那条，避免把别人刚登记的同名指纹误删。
            if (_byUser.TryGetValue(userId, out var previous)
                && !string.Equals(previous.CertFingerprint, entry.CertFingerprint, StringComparison.Ordinal)
                && _byFingerprint.TryGetValue(previous.CertFingerprint, out var owner)
                && string.Equals(owner, userId, StringComparison.Ordinal))
            {
                _byFingerprint.TryRemove(previous.CertFingerprint, out _);
            }

            _byUser[userId] = entry;
            _byFingerprint[entry.CertFingerprint] = userId;
        }
    }

    /// <summary>注销用户断开的端点。两个索引一起清。</summary>
    public void Remove(string userId)
    {
        ArgumentException.ThrowIfNullOrEmpty(userId);

        lock (_gate)
        {
            if (!_byUser.TryRemove(userId, out var entry))
            {
                return;
            }

            // 同一指纹可能已被新会话登记（顶号）：只在仍指向本用户时才删。
            if (_byFingerprint.TryGetValue(entry.CertFingerprint, out var owner)
                && string.Equals(owner, userId, StringComparison.Ordinal))
            {
                _byFingerprint.TryRemove(entry.CertFingerprint, out _);
            }
        }
    }

    /// <summary>取某用户的端点。未上报过返回 <c>false</c>。</summary>
    public bool TryGet(string userId, [NotNullWhen(true)] out EndpointEntry? entry) =>
        _byUser.TryGetValue(userId, out entry);

    /// <summary>
    /// 按证书指纹反查归属。查不到返回 <c>null</c>——调用方（反查处理器）统一按"无法确认"处理，
    /// 不区分"没这个人"与"他没上报端点"。
    /// </summary>
    public string? FindUserByFingerprint(string certFingerprint) =>
        _byFingerprint.TryGetValue(certFingerprint, out var userId) ? userId : null;
}
