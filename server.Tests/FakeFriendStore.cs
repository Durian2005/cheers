using Peerline.Server.Db;
using Peerline.Server.Protocol;

namespace Peerline.Server.Tests;

/// <summary>
/// 好友关系的内存 fake：够用来验「关系标注」与「排除自己」，不承担真库语义。
/// </summary>
/// <remarks>
/// 真库行为（双向两条、批量查询命中索引）由 <c>FriendStoreTests</c> 打 Category=Integration 覆盖；
/// 这里只回答「给定 viewer 与目标，关系是什么」。
/// </remarks>
internal sealed class FakeFriendStore : IFriendStore
{
    /// <summary>viewer → 好友集合。只存单向也能查，因为 <see cref="AddFriend"/> 会补另一条。</summary>
    private readonly Dictionary<string, HashSet<string>> _friends = new(StringComparer.Ordinal);

    /// <summary>待处理申请（from, to）。</summary>
    private readonly List<(string From, string To)> _pending = [];

    /// <summary>被调用次数，用于断言「批量查一次」而不是「逐条查」。</summary>
    public int RelationQueryCalls { get; private set; }

    /// <summary>建立双向好友关系。</summary>
    public void AddFriend(string a, string b)
    {
        Link(a, b);
        Link(b, a);
    }

    /// <summary>登记一条待处理申请。</summary>
    public void AddPending(string from, string to) => _pending.Add((from, to));

    /// <inheritdoc/>
    public Task<IReadOnlyDictionary<string, Relation>> GetRelationsAsync(
        string viewerId,
        IReadOnlyCollection<string> targetIds,
        CancellationToken cancellationToken = default)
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
