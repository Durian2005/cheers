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
    /// CI（runner 无 Mongo）按 filter 排除，本地验收必须跑；静默跳过是假绿，比红更危险。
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
            return database;
        }
        catch (Exception ex)
        {
            database.Dispose();
            Assert.Fail($"MongoDB 不可达（127.0.0.1:27017）：{ex.Message}——集成用例需要本地 MongoDB 服务。");
            throw; // Assert.Fail 必抛；此行仅为满足编译器。
        }
    }

    /// <summary>随机用户名：不与演示账号冲突、不留下可预测的测试垃圾。</summary>
    public static string UniqueUsername() => "t_" + Guid.NewGuid().ToString("N")[..12];
}
