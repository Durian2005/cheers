using MongoDB.Bson;
using MongoDB.Bson.Serialization.Attributes;
using MongoDB.Driver;
using Peerline.Server.Protocol;

namespace Peerline.Server.Db;

/// <summary>
/// 好友申请的状态取值，与 <c>docs/data-model.md</c> §2.3 逐字一致。
/// </summary>
/// <remarks>
/// 用字符串常量而不是 enum：文档规定落库值就是 <c>pending</c>/<c>accepted</c>/<c>rejected</c>，
/// 用 enum 还要额外挂 <see cref="BsonRepresentationAttribute"/> 才能得到小写，
/// 而驱动默认会把枚举名原样写进去（<c>Pending</c>），正好是文档里没有的那种值。
/// </remarks>
internal static class FriendRequestStatus
{
    /// <summary>待处理。</summary>
    public const string Pending = "pending";

    /// <summary>已同意。</summary>
    public const string Accepted = "accepted";

    /// <summary>已拒绝。</summary>
    public const string Rejected = "rejected";
}

/// <summary>
/// 好友关系文档（<c>friendships</c>）。**双向各一条**：查「我的好友」只需单键索引命中。
/// </summary>
internal sealed class FriendshipRecord
{
    /// <summary>主键。</summary>
    [BsonId]
    public ObjectId Id { get; set; }

    /// <summary>归属方 userId。</summary>
    [BsonElement("userId")]
    public string UserId { get; set; } = string.Empty;

    /// <summary>对方 userId。</summary>
    [BsonElement("friendId")]
    public string FriendId { get; set; } = string.Empty;

    /// <summary>备注名（本期未使用，字段留给后续）。</summary>
    [BsonElement("remark")]
    public string? Remark { get; set; }

    /// <summary>关系建立时间（UTC）。</summary>
    [BsonElement("createdAt")]
    public DateTime CreatedAt { get; set; }
}

/// <summary>好友申请文档（<c>friend_requests</c>）。</summary>
internal sealed class FriendRequestRecord
{
    /// <summary>主键。</summary>
    [BsonId]
    public ObjectId Id { get; set; }

    /// <summary>申请人 userId。</summary>
    [BsonElement("fromUserId")]
    public string FromUserId { get; set; } = string.Empty;

    /// <summary>被申请人 userId。</summary>
    [BsonElement("toUserId")]
    public string ToUserId { get; set; } = string.Empty;

    /// <summary>验证消息，可为空串（≤100 字符由处理器校验）。</summary>
    [BsonElement("message")]
    public string Message { get; set; } = string.Empty;

    /// <summary>状态，取值见 <see cref="FriendRequestStatus"/>。</summary>
    [BsonElement("status")]
    public string Status { get; set; } = FriendRequestStatus.Pending;

    /// <summary>申请时间（UTC）。</summary>
    [BsonElement("createdAt")]
    public DateTime CreatedAt { get; set; }

    /// <summary>处理时间（UTC）；未处理为 null。</summary>
    [BsonElement("handledAt")]
    public DateTime? HandledAt { get; set; }
}

/// <summary>好友关系存取接口。处理器只依赖它，单测用内存 fake。</summary>
internal interface IFriendStore
{
    /// <summary>
    /// 批量判定 <paramref name="viewerId"/> 与每个目标的关系。
    /// </summary>
    /// <returns>
    /// 目标 userId → 关系。三个集合连续查完再合并，**不逐条查库**——
    /// 搜索结果一屏 20 条，逐条查就是 20 次往返。
    /// </returns>
    /// <remarks>
    /// 优先级 <c>friend</c> &gt; <c>pending_out</c> &gt; <c>pending_in</c> &gt; <c>none</c>：
    /// 一个人同时是好友又有历史申请时，界面该显示「已是好友」。
    /// </remarks>
    Task<IReadOnlyDictionary<string, Relation>> GetRelationsAsync(
        string viewerId,
        IReadOnlyCollection<string> targetIds,
        CancellationToken cancellationToken = default);

    /// <summary>插入一条待处理申请。</summary>
    /// <exception cref="DuplicateFriendRequestException">
    /// 同一对用户已存在待处理申请（唯一索引拦截）。并发双击时靠它兜底。
    /// </exception>
    Task InsertRequestAsync(FriendRequestRecord request, CancellationToken cancellationToken = default);
}

/// <summary>同一对用户已有待处理申请。并发插入时由唯一索引兜底抛出。</summary>
/// <remarks>
/// 为什么不能只靠「查完再插」：两个请求可能同时查到「没有」，然后都插入。
/// 应用层查重挡住正常路径（重复点击），唯一索引挡住并发窗口——两层缺一不可。
/// </remarks>
public sealed class DuplicateFriendRequestException(string fromUserId, string toUserId)
    : Exception($"已有待处理的好友申请：{fromUserId} → {toUserId}");

/// <summary><see cref="IFriendStore"/> 的 MongoDB 实现。</summary>
internal sealed class MongoFriendStore(IMongoDatabase database) : IFriendStore
{
    private readonly IMongoCollection<FriendshipRecord> _friendships =
        database.GetCollection<FriendshipRecord>("friendships");

    private readonly IMongoCollection<FriendRequestRecord> _requests =
        database.GetCollection<FriendRequestRecord>("friend_requests");

    public async Task<IReadOnlyDictionary<string, Relation>> GetRelationsAsync(
        string viewerId,
        IReadOnlyCollection<string> targetIds,
        CancellationToken cancellationToken = default)
    {
        ArgumentException.ThrowIfNullOrEmpty(viewerId);
        ArgumentNullException.ThrowIfNull(targetIds);

        var result = new Dictionary<string, Relation>(targetIds.Count, StringComparer.Ordinal);
        foreach (var targetId in targetIds)
        {
            result[targetId] = Relation.None;
        }

        if (targetIds.Count == 0)
        {
            return result;
        }

        var ids = targetIds.ToArray();

        // 已是好友。friendships 双向各一条，所以按「我是 userId」这一侧查即可命中全部。
        var friendFilter = Builders<FriendshipRecord>.Filter.Eq(f => f.UserId, viewerId)
                           & Builders<FriendshipRecord>.Filter.In(f => f.FriendId, ids);
        foreach (var friendship in await _friendships.Find(friendFilter).ToListAsync(cancellationToken).ConfigureAwait(false))
        {
            result[friendship.FriendId] = Relation.Friend;
        }

        // 我发出、对方未处理的申请。
        var outgoingFilter = Builders<FriendRequestRecord>.Filter.Eq(r => r.FromUserId, viewerId)
                             & Builders<FriendRequestRecord>.Filter.In(r => r.ToUserId, ids)
                             & Builders<FriendRequestRecord>.Filter.Eq(r => r.Status, FriendRequestStatus.Pending);
        foreach (var request in await _requests.Find(outgoingFilter).ToListAsync(cancellationToken).ConfigureAwait(false))
        {
            // 只在还是 none 时写入：已建立的 friendship 优先级更高。
            if (result[request.ToUserId] == Relation.None)
            {
                result[request.ToUserId] = Relation.PendingOut;
            }
        }

        // 对方发出、我未处理的申请。
        var incomingFilter = Builders<FriendRequestRecord>.Filter.Eq(r => r.ToUserId, viewerId)
                             & Builders<FriendRequestRecord>.Filter.In(r => r.FromUserId, ids)
                             & Builders<FriendRequestRecord>.Filter.Eq(r => r.Status, FriendRequestStatus.Pending);
        foreach (var request in await _requests.Find(incomingFilter).ToListAsync(cancellationToken).ConfigureAwait(false))
        {
            if (result[request.FromUserId] == Relation.None)
            {
                result[request.FromUserId] = Relation.PendingIn;
            }
        }

        return result;
    }

    public async Task InsertRequestAsync(
        FriendRequestRecord request,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(request);

        try
        {
            await _requests.InsertOneAsync(request, cancellationToken: cancellationToken).ConfigureAwait(false);
        }
        catch (MongoWriteException ex) when (ex.WriteError.Code == 11000)
        {
            // 并发插入同一对用户的待处理申请：唯一索引（status=pending 的 partial unique）拦住第二个。
            throw new DuplicateFriendRequestException(request.FromUserId, request.ToUserId);
        }
    }
}
