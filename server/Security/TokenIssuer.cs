using System.Collections.Concurrent;
using System.Security.Cryptography;

namespace Peerline.Server.Security;

/// <summary>
/// 登录 token 的签发、登记与失效判定。
/// </summary>
/// <remarks>
/// 三条失效通道，缺一条都会留下长期可用的凭据：
/// <list type="number">
/// <item><b>过期</b>（默认 24 小时）：token 只存内存，到期即不可用；</item>
/// <item><b>单用户单 token</b>：重新登录会让上一次签发的 token 立即失效，
///       否则「用户改了密码、旧 token 还能继续用」；</item>
/// <item><b>容量上限</b>（默认 1 万）：只签发不回收就是内存泄漏，超限从最早签发的开始淘汰。</item>
/// </list>
///
/// <para>
/// **不在连接断开时撤销**：token 与连接的绑定由 <c>Session</c> 自己持有，
/// 断开即失去通道，留着登记不构成额外风险；而 M3 若要做「重连免密续期」，
/// token 必须在断开后仍有效一小会儿，否则续期无从谈起。这个窗口由 TTL 封顶。
/// </para>
///
/// <para>
/// 时钟可注入（<c>clock</c>）：测试用它在不睡觉的前提下断言过期行为，
/// 生产走 <see cref="DateTimeOffset.UtcNow"/>。
/// </para>
/// </remarks>
internal sealed class TokenIssuer
{
    /// <summary>默认有效期。超过这个时长，客户端必须重新登录。</summary>
    public static readonly TimeSpan DefaultTtl = TimeSpan.FromHours(24);

    /// <summary>默认容量上限。单机 1 万条是百万字节量级，够用且能挡住无限签发。</summary>
    public const int DefaultCapacity = 10_000;

    private readonly TimeSpan _ttl;
    private readonly int _capacity;
    private readonly Func<DateTimeOffset> _clock;

    /// <summary>token → 归属与到期时间。</summary>
    private readonly ConcurrentDictionary<string, TokenEntry> _entries = new();

    /// <summary>userId → 当前有效 token。用它维持「单用户单 token」，避免每次签发都遍历全表。</summary>
    private readonly ConcurrentDictionary<string, string> _current = new();

    /// <summary>签发顺序。容量超限时从队头淘汰；队列里允许有已被移除的 token，淘汰时跳过即可。</summary>
    private readonly ConcurrentQueue<string> _issued = new();

    /// <summary>
    /// 登记与淘汰串行化。两个并发 Issue 同时 Trim 会各自从队头取走一个，
    /// 结果可能把刚签发的新 token 挤掉——用一把锁换取可预测的淘汰顺序。
    /// 读路径（<see cref="Validate"/>）不进锁，仍是纯字典查询。
    /// </summary>
    private readonly object _gate = new();

    /// <summary>按默认参数构造（24 小时 / 1 万条）。</summary>
    public TokenIssuer()
        : this(DefaultTtl, DefaultCapacity)
    {
    }

    /// <summary>按指定参数构造。</summary>
    /// <param name="ttl">有效期，必须为正。</param>
    /// <param name="capacity">容量上限，必须为正。</param>
    /// <param name="clock">时钟，缺省取 UTC 当前时间。</param>
    public TokenIssuer(TimeSpan ttl, int capacity, Func<DateTimeOffset>? clock = null)
    {
        if (ttl <= TimeSpan.Zero)
        {
            throw new ArgumentOutOfRangeException(nameof(ttl), ttl, "有效期必须为正");
        }

        if (capacity <= 0)
        {
            throw new ArgumentOutOfRangeException(nameof(capacity), capacity, "容量上限必须为正");
        }

        _ttl = ttl;
        _capacity = capacity;
        _clock = clock ?? (() => DateTimeOffset.UtcNow);
    }

    /// <summary>当前登记的 token 数（含尚未被回收的过期项），用于容量断言与观测。</summary>
    public int Count => _entries.Count;

    /// <summary>签发 64 位小写十六进制 token（32 字节随机数），并登记归属。</summary>
    /// <remarks>
    /// 随机 256 bit，不编码任何明文信息；小写与 userId 的 hex 口径一致。
    /// 同一用户再次调用会让上一个 token 立即失效。
    /// </remarks>
    public string Issue(string userId)
    {
        ArgumentException.ThrowIfNullOrEmpty(userId);

        var token = Convert.ToHexString(RandomNumberGenerator.GetBytes(32)).ToLowerInvariant();

        lock (_gate)
        {
            // 单用户单 token：先让上一个失效，再登记新的。
            if (_current.TryGetValue(userId, out var previous))
            {
                _entries.TryRemove(previous, out _);
            }

            _current[userId] = token;
            _entries[token] = new TokenEntry(userId, _clock() + _ttl);
            _issued.Enqueue(token);

            TrimLocked();
        }

        return token;
    }

    /// <summary>按 token 查归属；无效或过期返回 <c>false</c>。</summary>
    public bool TryGetUserId(string token, out string userId)
    {
        if (TryGetEntry(token, out var entry))
        {
            userId = entry.UserId;
            return true;
        }

        userId = string.Empty;
        return false;
    }

    /// <summary>token 是否仍然有效（存在且未过期）。每个业务帧前调用。</summary>
    public bool Validate(string token) => TryGetEntry(token, out _);

    /// <summary>撤销单个 token（显式登出、异常终止时用）。</summary>
    public void Revoke(string token)
    {
        lock (_gate)
        {
            if (!_entries.TryRemove(token, out var entry))
            {
                return;
            }

            // 只有映射仍指向这个 token 时才删 userId 那一侧，避免误删刚签发的新 token。
            if (_current.TryGetValue(entry.UserId, out var current) && current == token)
            {
                _current.TryRemove(entry.UserId, out _);
            }
        }
    }

    /// <summary>
    /// 撤销某账号当前有效的 token，返回被撤销的那个（没有则 <c>null</c>）。
    /// </summary>
    /// <remarks>
    /// 改密码后必须调用：不撤销的话，泄露出去的旧凭据还能一直用到过期（默认 24 小时），
    /// 用户改了密码却什么都没挡住。单用户单 token 让这件事只需删一处映射。
    /// </remarks>
    public string? RevokeUser(string userId)
    {
        ArgumentException.ThrowIfNullOrEmpty(userId);

        lock (_gate)
        {
            if (!_current.TryRemove(userId, out var token))
            {
                return null;
            }

            _entries.TryRemove(token, out _);
            return token;
        }
    }

    private bool TryGetEntry(string token, out TokenEntry entry)
    {
        if (!_entries.TryGetValue(token, out entry))
        {
            return false;
        }

        if (entry.ExpiresAt > _clock())
        {
            return true;
        }

        // 过期即回收：过期条目不该等到容量淘汰时才被清掉。
        Revoke(token);
        return false;
    }

    /// <summary>容量淘汰。调用方必须已持有 <see cref="_gate"/>。</summary>
    private void TrimLocked()
    {
        while (_entries.Count > _capacity && _issued.TryDequeue(out var oldest))
        {
            if (!_entries.TryRemove(oldest, out var entry))
            {
                // 已被「单用户单 token」或显式撤销移除，队列里的这条是历史残留。
                continue;
            }

            if (_current.TryGetValue(entry.UserId, out var current) && current == oldest)
            {
                _current.TryRemove(entry.UserId, out _);
            }
        }
    }

    /// <summary>一条登记记录：归属与到期时刻。</summary>
    private readonly record struct TokenEntry(string UserId, DateTimeOffset ExpiresAt);
}
