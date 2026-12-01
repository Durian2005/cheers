using Peerline.Server.Db;
using Peerline.Server.Protocol;

namespace Peerline.Server.Tests;

/// <summary>
/// 好友关系的内存 fake：够用来验「关系标注」「排除自己」「重复申请拦截」，不承担真库语义。
/// </summary>
/// <remarks>
/// 真库行为（双向两条、批量查询命中索引、partial unique 拦并发）由 <c>FriendStoreTests</c>
/// 打 Category=Integration 覆盖；这里只回答「给定 viewer 与目标，关系是什么」。
///
/// <para>
/// 所有读写都过同一把锁：并发申请用例会从多个线程同时进 <see cref="InsertRequestAsync"/>，
/// 而 <see cref="List{T}"/> 不是线程安全的——不加锁时第二个线程会撞 InvalidOperationException，
/// 用例就测不到「唯一索引拦截」这条路径了。
/// </para>
/// </remarks>
internal sealed class FakeFriendStore : IFriendStore
{
    /// <summary>viewer → 好友集合。<see cref="AddFriend"/> 会同时写两个方向。</summary>
    private readonly Dictionary<string, HashSet<string>> _friends = new(StringComparer.Ordinal);

    /// <summary>待处理申请（from, to）。</summary>
    private readonly List<(string From, string To)> _pending = [];

    private readonly object _gate = new();

    /// <summary>被调用次数，用于断言「批量查一次」而不是「逐条查」。</summary>
    public int RelationQueryCalls { get; private set; }

    /// <summary>当前登记的待处理申请条数，用于断言「只落一条」。</summary>
    public int PendingCount
    {
        get
        {
            lock (_gate)
            {
                return _pending.Count;
            }
        }
    }

    /// <summary>建立双向好友关系。</summary>
    public void AddFriend(string a, string b)
    {
        lock (_gate)
        {
            Link(a, b);
            Link(b, a);
        }
    }

    /// <summary>登记一条待处理申请（不走幂等检查，用于构造前置状态）。</summary>
    public void AddPending(string from, string to)
    {
        lock (_gate)
        {
            _pending.Add((from, to));
        }
    }

    /// <inheritdoc/>
    public Task<IReadOnlyDictionary<string, Relation>> GetRelationsAsync(
        string viewerId,
        IReadOnlyCollection<string> targetIds,
        CancellationToken cancellationToken = default)
    {
        lock (_gate)
        {
            RelationQueryCalls++;

            var result = new Dictionary<string, Relation>(targetIds.Count, StringComparer.Ordinal);
            var mine = _friends.TryGetValue(viewerId, out var set) ? set : [];

            foreach (var targetId in targetIds)
            {
                if (mine.Contains(targetId))
                {
                    result[targetId] = Relation.Friend;
                }
                else if (_pending.Contains((viewerId, targetId)))
                {
                    result[targetId] = Relation.PendingOut;
                }
                else if (_pending.Contains((targetId, viewerId)))
                {
                    result[targetId] = Relation.PendingIn;
                }
                else
                {
                    result[targetId] = Relation.None;
                }
            }

            return Task.FromResult<IReadOnlyDictionary<string, Relation>>(result);
        }
    }

    /// <inheritdoc/>
    /// <remarks>模拟 partial unique 索引：同一对用户的待处理申请第二次插入会抛。</remarks>
    public Task InsertRequestAsync(FriendRequestRecord request, CancellationToken cancellationToken = default)
    {
        lock (_gate)
        {
            if (_pending.Contains((request.FromUserId, request.ToUserId)))
            {
                throw new DuplicateFriendRequestException(request.FromUserId, request.ToUserId);
            }

            _pending.Add((request.FromUserId, request.ToUserId));
            return Task.CompletedTask;
        }
    }

    private void Link(string from, string to)
    {
        if (!_friends.TryGetValue(from, out var set))
        {
            set = new HashSet<string>(StringComparer.Ordinal);
            _friends[from] = set;
        }

        set.Add(to);
    }
}
