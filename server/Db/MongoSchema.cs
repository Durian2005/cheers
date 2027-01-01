using MongoDB.Bson;
using MongoDB.Driver;

namespace Peerline.Server.Db;

/// <summary>
/// 服务端库（<c>im_server</c>）的索引定义与幂等对齐。
/// </summary>
/// <remarks>
/// 此前索引只由 <c>scripts/init-db.js</c> 建：那需要本机装 mongosh 且有人先跑过脚本。
/// 在全新机器或 CI 空库上没跑过脚本时，集合照样能读写，只是唯一索引静默缺失——
/// 「并发注册同名」「并发重复申请」的兜底会悄悄失效，等真出问题才暴露。
/// 索引是服务端的数据契约，必须由服务端自己保证；定义与 <c>docs/data-model.md</c> §2 和
/// <c>scripts/init-db.js</c> 逐条对应，改一处必须三处同改。
/// </remarks>
internal static class MongoSchema
{
    /// <summary>一条索引规格：集合、升序字段列表、是否唯一、可选的 partial 过滤条件。</summary>
    private sealed record IndexSpec(
        string Collection,
        string[] Fields,
        bool Unique,
        BsonDocument? PartialFilter = null);

    /// <summary><c>im_server</c> 的全部索引（与 <c>scripts/init-db.js</c> 的 INDEXES 前半段一致）。</summary>
    private static readonly IndexSpec[] ServerIndexes =
    [
        // users：登录名唯一，并发注册同名由它兜底（处理器把 E11000 转成 1002）。
        new("users", ["username"], Unique: true),
        // friendships：同一对用户只留一条单向关系。
        new("friendships", ["userId", "friendId"], Unique: true),
        // friend_requests：拉「待我处理」列表。
        new("friend_requests", ["toUserId", "status"], Unique: false),
        // friend_requests：同一对用户的待处理申请只能一条；已处理的要允许重复累积，故用 partial。
        new(
            "friend_requests",
            ["fromUserId", "toUserId", "status"],
            Unique: true,
            PartialFilter: new BsonDocument("status", FriendRequestStatus.Pending)),
        // online_sessions：一个账号只有一条在线记录。
        new("online_sessions", ["userId"], Unique: true),
    ];

    /// <summary>
    /// 幂等对齐服务端库索引：缺的建上，同 key 但选项不一致的（如普通索引升级为 partial unique）
    /// 先删后建。只动索引结构，不碰任何数据。
    /// </summary>
    public static async Task EnsureIndexesAsync(IMongoDatabase database, CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(database);

        foreach (var group in ServerIndexes.GroupBy(spec => spec.Collection))
        {
            var collection = database.GetCollection<BsonDocument>(group.Key);
            var existing = await ListIndexesAsync(collection, cancellationToken).ConfigureAwait(false);

            foreach (var spec in group)
            {
                var key = KeyOf(spec).ToJson();
                existing.TryGetValue(key, out var found);

                // 同 key 不同选项时 createIndex 会抛 IndexOptionsConflict：先删旧索引再建新的。
                if (found is not null && !SameOptions(found, spec))
                {
                    await collection.Indexes
                        .DropOneAsync(found["name"].AsString, cancellationToken)
                        .ConfigureAwait(false);
                    found = null;
                }

                // createIndex 本身幂等：同 spec 重复调用是空操作，已有且一致就跳过，省一次往返。
                if (found is not null)
                {
                    continue;
                }

                var options = new CreateIndexOptions<BsonDocument> { Unique = spec.Unique };
                if (spec.PartialFilter is not null)
                {
                    options.PartialFilterExpression = spec.PartialFilter;
                }

                await collection.Indexes
                    .CreateOneAsync(new CreateIndexModel<BsonDocument>(KeyOf(spec), options), cancellationToken: cancellationToken)
                    .ConfigureAwait(false);
            }
        }
    }

    /// <summary>按 key 的规范 JSON 索引现有索引文档；集合不存在时返回空表。</summary>
    private static async Task<Dictionary<string, BsonDocument>> ListIndexesAsync(
        IMongoCollection<BsonDocument> collection,
        CancellationToken cancellationToken)
    {
        var indexes = new Dictionary<string, BsonDocument>(StringComparer.Ordinal);
        try
        {
            using var cursor = await collection.Indexes.ListAsync(cancellationToken).ConfigureAwait(false);
            while (await cursor.MoveNextAsync(cancellationToken).ConfigureAwait(false))
            {
                foreach (var doc in cursor.Current)
                {
                    if (doc.TryGetValue("key", out var key) && key.IsBsonDocument)
                    {
                        indexes[key.AsBsonDocument.ToJson()] = doc;
                    }
                }
            }
        }
        catch (MongoCommandException ex) when (ex.Code == 26)
        {
            // NamespaceNotFound：集合还不存在。下面 createIndex 会隐式建集合，这里当作没有索引。
        }

        return indexes;
    }

    /// <summary>把规格转成驱动认识的升序索引键定义。</summary>
    private static IndexKeysDefinition<BsonDocument> KeyOf(IndexSpec spec)
    {
        var parts = spec.Fields
            .Select(field => (IndexKeysDefinition<BsonDocument>)Builders<BsonDocument>.IndexKeys.Ascending(field))
            .ToArray();

        return parts.Length == 1
            ? parts[0]
            : Builders<BsonDocument>.IndexKeys.Combine(parts);
    }

    /// <summary>比较现有索引与规格的选项是否一致（只比较本项目实际用到的 unique 与 partialFilterExpression）。</summary>
    private static bool SameOptions(BsonDocument existing, IndexSpec spec)
    {
        var existingUnique = existing.TryGetValue("unique", out var unique) && unique.ToBoolean();
        if (existingUnique != spec.Unique)
        {
            return false;
        }

        existing.TryGetValue("partialFilterExpression", out var existingPartial);
        if (spec.PartialFilter is null)
        {
            return existingPartial is null || existingPartial.IsBsonNull;
        }

        return existingPartial is not null
            && existingPartial.IsBsonDocument
            && existingPartial.AsBsonDocument.ToJson() == spec.PartialFilter.ToJson();
    }
}
