using MongoDB.Bson;
using MongoDB.Driver;
using Peerline.Server.Db;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>集成测试共享的 Mongo 探活与随机用户名工具。</summary>
internal static class MongoTestSupport
{
    /// <summary>
    /// 探活并返回 Database。不可达时直接红并给出原因——这些用例打 Category=Integration，
    /// CI 与本地都要求 MongoDB 可达（CI 由 start-mongodb action 拉起 runner 预装的服务）；
    /// 静默跳过是假绿，比红更危险。
    /// </summary>
    public static async Task<Database> RequireMongoAsync()
    {
        var database = new Database();
        try
        {
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(3));
            await database.ServerDb.RunCommandAsync(
                new BsonDocumentCommand<BsonDocument>(new BsonDocument("ping", 1)),
                cancellationToken: timeout.Token);

            // CI runner 上是空库，没跑过 scripts/init-db.js：索引由服务端同一份定义建齐，
            // 测试的自足性不依赖外部脚本的执行次序（依赖唯一索引的用例才能在全新库上真跑）。
            // 另起计时：首次建集合 + 5 条索引可能超过上面 ping 的 3 秒预算。
            using var schemaTimeout = new CancellationTokenSource(TimeSpan.FromSeconds(10));
            await MongoSchema.EnsureIndexesAsync(database.ServerDb, schemaTimeout.Token);
            return database;
        }
        catch (Exception ex)
        {
            database.Dispose();
            Assert.Fail($"MongoDB 不可达（127.0.0.1:27017）：{ex.Message}——集成用例需要本地 MongoDB 服务。");
            throw; // Assert.Fail 必抛；此行仅为满足编译器。
        }
    }

    /// <summary>
    /// 随机账号编号：形如 `202638472`（四位年 + 五位随机序号）。
    /// </summary>
    /// <remarks>
    /// 用编号而不是可读名：注册只接受服务端分配的编号形态（`年月日式九位数字`）。
    /// 序号落在 10000+ 段，不与真实分配（从 00001 递增）重叠，也不会留下可预测的测试垃圾。
    /// </remarks>
    public static string UniqueAccountNumber()
        => AccountNumber.Format(2026, Random.Shared.Next(10_000, 99_999));
}
