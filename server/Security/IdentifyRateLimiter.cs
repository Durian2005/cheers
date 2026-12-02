namespace Peerline.Server.Security;

/// <summary>
/// 身份反查（<c>PEER_IDENTIFY_REQ</c>）的每会话限流器：滑动窗口，默认 30 次/分钟。
/// </summary>
/// <remarks>
/// 反查的正常用法是「每建一条 P2P 连接查一次」，30 次/分钟对真人来说绰绰有余。
/// 设这道闸门的目的不是防暴力破解（指纹是 256 位，枚举不出来），而是防**拿它当探测器**：
/// 脚本可以批量伪造指纹，观察哪些能查到归属，从而摸清系统里有哪些人在线。
///
/// <para>
/// 触发限流时**不记录本次**。否则持续刷会让窗口一直满着，正常请求永远进不来；
/// 而记录与否对攻击者没有区别——他本来就已经被挡住了。
/// </para>
///
/// <para>
/// 状态是每会话一份（<see cref="Session"/> 里一个字段），不做全局共享：
/// 全局闸门会让一个人刷爆之后把所有人挡住，那是另一种拒绝服务。
/// </para>
/// </remarks>
internal sealed class IdentifyRateLimiter
{
    /// <summary>默认上限：30 次。</summary>
    public const int DefaultLimit = 30;

    /// <summary>默认窗口：1 分钟。</summary>
    public static readonly TimeSpan DefaultWindow = TimeSpan.FromMinutes(1);

    private readonly int _limit;
    private readonly TimeSpan _window;
    private readonly Func<DateTimeOffset> _clock;
    private readonly Queue<DateTimeOffset> _hits = new();
    private readonly object _gate = new();

    /// <summary>
    /// 构造限流器。
    /// </summary>
    /// <param name="limit">窗口内允许的次数。</param>
    /// <param name="window">滑动窗口长度。</param>
    /// <param name="clock">时间源；测试注入假时钟，生产走 <see cref="DateTimeOffset.UtcNow"/>。</param>
    public IdentifyRateLimiter(
        int limit = DefaultLimit,
        TimeSpan? window = null,
        Func<DateTimeOffset>? clock = null)
    {
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(limit);

        _limit = limit;
        _window = window ?? DefaultWindow;
        _clock = clock ?? (() => DateTimeOffset.UtcNow);
    }

    /// <summary>
    /// 尝试占用一次配额。
    /// </summary>
    /// <returns>允许放行返回 <c>true</c>；已超限返回 <c>false</c>（调用方按"无法确认"作答，不断连接）。</returns>
    public bool TryAcquire()
    {
        lock (_gate)
        {
            var now = _clock();
            var cutoff = now - _window;

            // 队列按时间有序，过期的一定在队头：弹出即可，不需要整体扫描。
            while (_hits.Count > 0 && _hits.Peek() <= cutoff)
            {
                _hits.Dequeue();
            }

            if (_hits.Count >= _limit)
            {
                return false;
            }

            _hits.Enqueue(now);
            return true;
        }
    }
}
