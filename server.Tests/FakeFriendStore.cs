using Peerline.Server.Db;
using Peerline.Server.Protocol;

namespace Peerline.Server.Tests;

/// <summary>
/// 好友关系的内存 fake：够用来验「关系标注」「重复申请拦截」「同意/拒绝」，不承担真库语义。
/// </summary>
/// <remarks>
/// 真库行为（双向两条、批量查询命中索引、partial unique 拦并发、条件更新的并发保护）
/// 由 <c>FriendStoreTests</c> 打 Category=Integration 覆盖。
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

    /// <summary>申请记录，含历史（accepted / rejected 也留着），与真库语义一致。</summary>
    private readonly List<FriendRequestRecord> _requests = [];

    private readonly object _gate = new();

    /// <summary>被调用次数，用于断言「批量查一次」而不是「逐条查」。</summary>
    public int RelationQueryCalls { get; private set; }

    /// <summary>当前**待处理**的申请条数，用于断言「只落一条」。</summary>
    public int PendingCount
    {
        get
        {
            lock (_gate)
            {
                return _requests.Count(r => r.Status == FriendRequestStatus.Pending);
            }
        }
    }

    /// <summary>申请记录总数（含历史），用于断言「历史保留」。</summary>
    public int RequestCount
    {
        get
        {
            lock (_gate)
            {
                return _requests.Count;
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
    public void AddPending(string from, string to, string message = "")
    {
        lock (_gate)
        {
            _requests.Add(new FriendRequestRecord
            {
                FromUserId = from,
                ToUserId = to,
                Message = message,
                Status = FriendRequestStatus.Pending,
                CreatedAt = DateTime.UtcNow,
            });
        }
    }

    /// <summary>取某对用户最近一条申请记录，供断言状态用。</summary>
    public FriendRequestRecord? FindRequest(string from, string to)
    {
        lock (_gate)
        {
            return _requests.LastOrDefault(r =>
                string.Equals(r.FromUserId, from, StringComparison.Ordinal)
                && string.Equals(r.ToUserId, to, StringComparison.Ordinal));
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
                else if (HasPending(viewerId, targetId))
                {
                    result[targetId] = Relation.PendingOut;
                }
                else if (HasPending(targetId, viewerId))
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
            if (HasPending(request.FromUserId, request.ToUserId))
            {
                throw new DuplicateFriendRequestException(request.FromUserId, request.ToUserId);
            }

            _requests.Add(request);
            return Task.CompletedTask;
        }
    }

    /// <inheritdoc/>
    public Task<IReadOnlyList<FriendRequestRecord>> ListPendingAsync(
        string toUserId,
        int limit,
        CancellationToken cancellationToken = default)
    {
        lock (_gate)
        {
            IReadOnlyList<FriendRequestRecord> items = _requests
                .Where(r => string.Equals(r.ToUserId, toUserId, StringComparison.Ordinal)
                            && r.Status == FriendRequestStatus.Pending)
                .OrderByDescending(r => r.CreatedAt)
                .Take(limit)
                .ToList();

            return Task.FromResult(items);
        }
    }

    /// <inheritdoc/>
    public Task<bool> AcceptRequestAsync(
        string fromUserId,
        string toUserId,
        DateTime at,
        CancellationToken cancellationToken = default)
    {
        lock (_gate)
        {
            var request = FindPendingRequest(fromUserId, toUserId);
            if (request is null)
            {
                return Task.FromResult(false);
            }

            // 与真库同序：先建立关系（幂等），再改状态。
            Link(toUserId, fromUserId);
            Link(fromUserId, toUserId);
            request.Status = FriendRequestStatus.Accepted;
            request.HandledAt = at;

            return Task.FromResult(true);
        }
    }

    /// <inheritdoc/>
    public Task<bool> RejectRequestAsync(
        string fromUserId,
        string toUserId,
        DateTime at,
        CancellationToken cancellationToken = default)
    {
        lock (_gate)
        {
            var request = FindPendingRequest(fromUserId, toUserId);
            if (request is null)
            {
                return Task.FromResult(false);
            }

            request.Status = FriendRequestStatus.Rejected;
            request.HandledAt = at;
            return Task.FromResult(true);
        }
    }

    /// <inheritdoc/>
    public Task<IReadOnlyList<string>> ListFriendIdsAsync(
        string userId,
        CancellationToken cancellationToken = default)
    {
        lock (_gate)
        {
            IReadOnlyList<string> ids = _friends.TryGetValue(userId, out var set)
                ? set.ToArray()
                : [];

            return Task.FromResult(ids);
        }
    }

    private FriendRequestRecord? FindPendingRequest(string from, string to)
        => _requests.LastOrDefault(r =>
            string.Equals(r.FromUserId, from, StringComparison.Ordinal)
            && string.Equals(r.ToUserId, to, StringComparison.Ordinal)
            && r.Status == FriendRequestStatus.Pending);

    private bool HasPending(string from, string to) => FindPendingRequest(from, to) is not null;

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
