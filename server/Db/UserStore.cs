using System.Text.RegularExpressions;
using MongoDB.Bson;
using MongoDB.Bson.Serialization.Attributes;
using MongoDB.Driver;

namespace Peerline.Server.Db;

/// <summary>唯一性冲突：注册撞 <c>username</c> 唯一索引（E11000）时由存储层抛出。</summary>
/// <remarks>
/// 查重靠查询、兜底靠索引——两个并发注册同名账号时，只有唯一索引能保证只成功一个，
/// 处理器捕获本异常后应回 1002。
/// </remarks>
public sealed class UsernameTakenException(string username)
    : Exception($"用户名已被占用：{username}");

/// <summary>
/// 账号文档，结构与 <c>docs/data-model.md</c> §2.1 一致，字段名用 <see cref="BsonElementAttribute"/>
/// 映射为文档里的蛇形名——C# 属性保持 PascalCase，不迁就存储格式。
/// </summary>
internal sealed class UserRecord
{
    /// <summary>文档主键；对外暴露时以 24 位十六进制字符串作为 userId（见 M1.md §〇）。</summary>
    [BsonId]
    public ObjectId Id { get; set; }

    /// <summary>登录名，唯一索引约束。</summary>
    [BsonElement("username")]
    public string Username { get; set; } = string.Empty;

    /// <summary>两段式哈希的落库串（服务端二次哈希结果），永不进日志。</summary>
    [BsonElement("passwordHash")]
    public string PasswordHash { get; set; } = string.Empty;

    /// <summary>显示名。</summary>
    [BsonElement("nickname")]
    public string Nickname { get; set; } = string.Empty;

    /// <summary>内置头像 id（a1…a12）或 f:&lt;fileId&gt;，注册阶段恒为空。</summary>
    [BsonElement("avatar")]
    public string? Avatar { get; set; }

    /// <summary>个性签名，注册阶段恒为空。</summary>
    [BsonElement("signature")]
    public string? Signature { get; set; }

    /// <summary>注册时间（UTC）。</summary>
    [BsonElement("createdAt")]
    public DateTime CreatedAt { get; set; }

    /// <summary>最近一次登录时间（UTC），登录成功时刷新。</summary>
    [BsonElement("lastLoginAt")]
    public DateTime? LastLoginAt { get; set; }

    /// <summary>userId 的对外形态：24 位小写十六进制字符串。</summary>
    public string UserId => Id.ToString();
}

/// <summary>账号存取接口。处理器只依赖它，单测用内存 fake，不碰真库。</summary>
internal interface IUserStore
{
    /// <summary>按用户名查账号；不存在返回 null。调用方不得据此区分「不存在」与「密码错」（FR-A2）。</summary>
    Task<UserRecord?> FindByUsernameAsync(string username, CancellationToken cancellationToken = default);

    /// <summary>
    /// 按 userId 查账号；不存在或 id 格式非法都返回 null。
    /// </summary>
    /// <remarks>
    /// id 来自对端负载，可能是任意字符串。格式非法不抛异常——那是攻击者可控输入，
    /// 抛异常等于把「解析失败」的堆栈暴露出去；按「不存在」处理即可（FRIEND_ADD 回 1004）。
    /// </remarks>
    Task<UserRecord?> FindByUserIdAsync(string userId, CancellationToken cancellationToken = default);

    /// <summary>
    /// 批量按 id 取账号，用于给列表项补昵称/头像/签名。
    /// </summary>
    /// <remarks>
    /// 列表一屏最多 50 条，逐条查就是 50 次往返；这里一次 <c>$in</c> 拿完。
    /// 返回顺序不保证，调用方按 <see cref="UserRecord.UserId"/> 建字典。
    /// </remarks>
    Task<IReadOnlyList<UserRecord>> FindByIdsAsync(
        IReadOnlyCollection<string> userIds,
        CancellationToken cancellationToken = default);

    /// <summary>插入新账号。撞唯一索引抛 <see cref="UsernameTakenException"/>。</summary>
    Task InsertAsync(UserRecord user, CancellationToken cancellationToken = default);

    /// <summary>
    /// 取出指定年份的下一个账号序号（`counters` 集合原子自增），返回分配到的序号（从 1 起）。
    /// </summary>
    /// <remarks>
    /// **不能"查 count 再 +1"**：并发注册时两个人会拿到同一个号，撞唯一索引后整条注册都得重试，
    /// 而那时 stage1 已经算过、一次往返也白跑了。`$inc` + `upsert` 把分配交给库保证原子。
    /// 序号按年分段：`_id = "userSeq:2026"`，跨年从 1 重新开始。
    /// </remarks>
    Task<long> NextUserSequenceAsync(int year, CancellationToken cancellationToken = default);

    /// <summary>
    /// 更新资料：只写传入的字段（<c>null</c> 表示"这一项不动"），返回落库后的账号。
    /// </summary>
    /// <returns>账号不存在（或 id 格式非法）时返回 <c>null</c>。</returns>
    /// <remarks>
    /// 用一次 <c>FindOneAndUpdate</c> 读完返回，而不是 <c>UpdateOne</c> + 再查：
    /// 后者在并发保存时可能读到另一次修改的结果，回给客户端的资料就不是本次提交的值。
    /// </remarks>
    Task<UserRecord?> UpdateProfileAsync(
        string userId,
        string? nickname,
        string? signature,
        string? avatar,
        CancellationToken cancellationToken = default);

    /// <summary>登录成功后刷新 <c>lastLoginAt</c>。失败只记日志不抛——时间戳不比登录本身重要。</summary>
    Task TouchLastLoginAsync(string username, DateTime at, CancellationToken cancellationToken = default);

    /// <summary>改密码：只替换 <c>passwordHash</c>（客户端 stage1 再套一层第二段哈希后的整串）。</summary>
    /// <returns>账号不存在（或 id 格式非法）时返回 <c>false</c>。</returns>
    Task<bool> UpdatePasswordAsync(
        string userId,
        string passwordHash,
        CancellationToken cancellationToken = default);

    /// <summary>
    /// 按用户名搜索：精确匹配排最前，其后是前缀匹配。
    /// </summary>
    /// <remarks>
    /// 只做匹配，不做关系标注与「排除自己」——那两件事依赖好友关系，
    /// 由处理器组合 <see cref="IFriendStore"/> 完成，存储层保持单一职责。
    /// </remarks>
    Task<IReadOnlyList<UserRecord>> SearchByUsernamePrefixAsync(
        string keyword,
        int limit,
        CancellationToken cancellationToken = default);
}

/// <summary><see cref="IUserStore"/> 的 MongoDB 实现。</summary>
internal sealed class MongoUserStore(IMongoDatabase database) : IUserStore
{
    private readonly IMongoCollection<UserRecord> _users = database.GetCollection<UserRecord>("users");

    public async Task<UserRecord?> FindByUsernameAsync(string username, CancellationToken cancellationToken = default)
    {
        var filter = Builders<UserRecord>.Filter.Eq(u => u.Username, username);
        return await _users.Find(filter).FirstOrDefaultAsync(cancellationToken).ConfigureAwait(false);
    }

    public async Task<UserRecord?> FindByUserIdAsync(string userId, CancellationToken cancellationToken = default)
    {
        // ObjectId 只接受 24 位十六进制；对端随便发个 "u_1001" 时这里返回 false，不当异常。
        if (!ObjectId.TryParse(userId, out var objectId))
        {
            return null;
        }

        var filter = Builders<UserRecord>.Filter.Eq(u => u.Id, objectId);
        return await _users.Find(filter).FirstOrDefaultAsync(cancellationToken).ConfigureAwait(false);
    }

    public async Task<IReadOnlyList<UserRecord>> FindByIdsAsync(
        IReadOnlyCollection<string> userIds,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(userIds);
        if (userIds.Count == 0)
        {
            return [];
        }

        // 只保留合法 ObjectId：调用方传进来的 id 可能混着脏数据，
        // 让 $in 里带一个 "u_1001" 会白跑一趟。
        var objectIds = new List<ObjectId>(userIds.Count);
        foreach (var userId in userIds)
        {
            if (ObjectId.TryParse(userId, out var objectId))
            {
                objectIds.Add(objectId);
            }
        }

        if (objectIds.Count == 0)
        {
            return [];
        }

        var filter = Builders<UserRecord>.Filter.In(u => u.Id, objectIds);
        return await _users.Find(filter).ToListAsync(cancellationToken).ConfigureAwait(false);
    }

    public async Task InsertAsync(UserRecord user, CancellationToken cancellationToken = default)
    {
        try
        {
            // Id 留空由驱动分配；调用方负责其余字段的合法性（格式校验是处理器的职责）。
            await _users.InsertOneAsync(user, cancellationToken: cancellationToken).ConfigureAwait(false);
        }
        catch (MongoWriteException ex) when (ex.WriteError.Code == 11000)
        {
            // 并发注册同名账号的竞态只能在这里兜住：查询查重永远可能两个都看到「不存在」。
            throw new UsernameTakenException(user.Username);
        }
    }

    public async Task<long> NextUserSequenceAsync(int year, CancellationToken cancellationToken = default)
    {
        // 计数器单独一个集合，不塞进 users：userSeq 是"全局状态"，混进业务文档会让
        // 每次统计账号都得多过滤一条假数据。
        var counters = database.GetCollection<BsonDocument>("counters");
        var filter = Builders<BsonDocument>.Filter.Eq("_id", $"userSeq:{year}");
        var update = Builders<BsonDocument>.Update.Inc("seq", 1L);

        // upsert + After：首次调用凭空建文档并从 1 开始；返回的是自增后的值，
        // 所以"分配"和"读取"是同一次原子操作，中间不存在别的请求插队的窗口。
        var options = new FindOneAndUpdateOptions<BsonDocument>
        {
            IsUpsert = true,
            ReturnDocument = ReturnDocument.After,
        };

        var doc = await counters
            .FindOneAndUpdateAsync(filter, update, options, cancellationToken)
            .ConfigureAwait(false);

        return doc["seq"].ToInt64();
    }

    public async Task<UserRecord?> UpdateProfileAsync(        string userId,
        string? nickname,
        string? signature,
        string? avatar,
        CancellationToken cancellationToken = default)
    {
        ArgumentException.ThrowIfNullOrEmpty(userId);

        // id 来自已认证会话，但仍按「格式非法 = 不存在」处理：
        // 这里抛异常只能得到一个 500，而调用方要的是「账号不在了」。
        if (!ObjectId.TryParse(userId, out var objectId))
        {
            return null;
        }

        var updates = new List<UpdateDefinition<UserRecord>>(3);
        if (nickname is not null)
        {
            updates.Add(Builders<UserRecord>.Update.Set(u => u.Nickname, nickname));
        }

        if (signature is not null)
        {
            updates.Add(Builders<UserRecord>.Update.Set(u => u.Signature, signature));
        }

        if (avatar is not null)
        {
            updates.Add(Builders<UserRecord>.Update.Set(u => u.Avatar, avatar));
        }

        // 空更新会让 Mongo 抛 "update document must have at least one element"，
        // 处理器已经拦了这种情况，这里再兜一次：返回当前文档，语义上等于"什么都没改"。
        if (updates.Count == 0)
        {
            return await FindByUserIdAsync(userId, cancellationToken).ConfigureAwait(false);
        }

        var options = new FindOneAndUpdateOptions<UserRecord>
        {
            ReturnDocument = ReturnDocument.After,
        };

        return await _users
            .FindOneAndUpdateAsync(
                Builders<UserRecord>.Filter.Eq(u => u.Id, objectId),
                Builders<UserRecord>.Update.Combine(updates),
                options,
                cancellationToken)
            .ConfigureAwait(false);
    }

    public async Task TouchLastLoginAsync(string username, DateTime at, CancellationToken cancellationToken = default)
    {
        var filter = Builders<UserRecord>.Filter.Eq(u => u.Username, username);
        var update = Builders<UserRecord>.Update.Set(u => u.LastLoginAt, at);
        await _users.UpdateOneAsync(filter, update, cancellationToken: cancellationToken).ConfigureAwait(false);
    }

    public async Task<bool> UpdatePasswordAsync(
        string userId,
        string passwordHash,
        CancellationToken cancellationToken = default)
    {
        ArgumentException.ThrowIfNullOrEmpty(userId);
        ArgumentException.ThrowIfNullOrEmpty(passwordHash);

        // 与 UpdateProfileAsync 同口径：id 来自已认证会话，但格式非法仍按"账号不在了"处理。
        if (!ObjectId.TryParse(userId, out var objectId))
        {
            return false;
        }

        var result = await _users
            .UpdateOneAsync(
                Builders<UserRecord>.Filter.Eq(u => u.Id, objectId),
                Builders<UserRecord>.Update.Set(u => u.PasswordHash, passwordHash),
                cancellationToken: cancellationToken)
            .ConfigureAwait(false);

        // MatchedCount 才是"账号是否存在"的答案；ModifiedCount 会在新旧哈希相同时为 0。
        return result.MatchedCount > 0;
    }

    public async Task<IReadOnlyList<UserRecord>> SearchByUsernamePrefixAsync(
        string keyword,
        int limit,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(keyword);
        if (keyword.Length == 0 || limit <= 0)
        {
            return [];
        }

        // 关键词来自用户输入，必须转义：不转义时 "." 会匹配任意字符、
        // 单独的 "(" 会让正则编译失败，两者都会把一次搜索变成 500。
        var prefixFilter = Builders<UserRecord>.Filter.Regex(
            u => u.Username,
            new BsonRegularExpression("^" + Regex.Escape(keyword)));

        var matches = await _users.Find(prefixFilter)
            .Limit(limit)
            .ToListAsync(cancellationToken)
            .ConfigureAwait(false);

        // 精确匹配单独查一次：前缀命中可能很多，而「搜完整用户名」是主路径，
        // 不能因为无排序被挤到第 limit 条之外。两次单键查询比在内存里赌顺序可靠。
        var exactFilter = Builders<UserRecord>.Filter.Eq(u => u.Username, keyword);
        var exact = await _users.Find(exactFilter)
            .FirstOrDefaultAsync(cancellationToken)
            .ConfigureAwait(false);

        if (exact is null)
        {
            return matches;
        }

        var ordered = new List<UserRecord>(Math.Min(limit, matches.Count + 1)) { exact };
        foreach (var user in matches)
        {
            if (user.Id != exact.Id)
            {
                ordered.Add(user);
            }
        }

        return ordered.Count > limit ? ordered[..limit] : ordered;
    }
}
