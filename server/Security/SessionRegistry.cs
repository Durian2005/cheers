using System.Collections.Concurrent;

namespace Peerline.Server.Security;

/// <summary>
/// 在线会话目录：<c>userId</c> → 当前控制通道会话。
/// </summary>
/// <remarks>
/// 运行时真源就是这张内存表；<c>online_sessions</c> 集合只用于审计与调试
/// （data-model §2.4）—— 在线状态是秒级变化的，落库再读必然滞后。
///
/// <para>
/// 一个账号只允许一条在线会话（决策 D5：新连接顶掉旧连接）。因此
/// <see cref="Register"/> 必须返回被顶掉的旧会话，由调用方断开它；
/// 而 <see cref="Unregister"/> 必须校验「登记的还是不是我」——
/// 被顶掉的旧会话稍后才退出，它退出时不能把新会话的登记删掉。
/// </para>
///
/// <para>
/// 写操作用锁串行化（登录/登出不是热点，一天几百次），读操作无锁走
/// <see cref="ConcurrentDictionary{TKey,TValue}"/>：好友列表会按好友数逐个查询在线状态，
/// 那条路径不能排队等锁。
/// </para>
/// </remarks>
internal sealed class SessionRegistry
{
    private readonly ConcurrentDictionary<string, Session> _byUser = new();
    private readonly object _gate = new();

    /// <summary>登记会话，返回被顶掉的旧会话（没有则为 <c>null</c>）。</summary>
    public Session? Register(string userId, Session session)
    {
        ArgumentException.ThrowIfNullOrEmpty(userId);
        ArgumentNullException.ThrowIfNull(session);

        lock (_gate)
        {
            _byUser.TryGetValue(userId, out var previous);
            _byUser[userId] = session;
            return previous;
        }
    }

    /// <summary>
    /// 注销会话。只有登记的仍是 <paramref name="session"/> 时才移除。
    /// </summary>
    /// <remarks>
    /// 这个判等是必需的：账号被新连接顶掉后，旧会话要过一会儿才跑完 <c>finally</c>，
    /// 无条件移除会让目录里丢掉正在服务的新会话，表现为「刚登录就显示离线」。
    /// </remarks>
    /// <returns>
    /// 真的摘掉了自己那一条返回 <c>true</c>；已被新会话顶掉（本会话退出得晚）返回 <c>false</c>。
    /// </returns>
    public bool Unregister(string userId, Session session)
    {
        lock (_gate)
        {
            if (_byUser.TryGetValue(userId, out var current) && ReferenceEquals(current, session))
            {
                return _byUser.TryRemove(userId, out _);
            }

            return false;
        }
    }

    /// <summary>该用户当前是否在线。</summary>
    public bool IsOnline(string userId) => _byUser.ContainsKey(userId);

    /// <summary>取该用户当前的会话句柄（跨会话推送用）；不在线返回 <c>null</c>。</summary>
    public Session? Find(string userId) => _byUser.TryGetValue(userId, out var session) ? session : null;

    /// <summary>当前在线用户快照，用于日志与测试断言。</summary>
    public IReadOnlyCollection<string> OnlineUserIds => _byUser.Keys.ToArray();
}
