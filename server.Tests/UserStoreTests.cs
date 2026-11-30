using MongoDB.Bson;
using MongoDB.Driver;
using Peerline.Server.Db;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// MongoUserStore 集成测试：打本机真库，与 scripts/init-db.js 建出的索引对拍。
/// 打 <c>Category=Integration</c> 标记：CI 的服务端 job 用 --filter 排除（runner 上没有 Mongo），
/// 本地验收必须跑。库不可达时这些用例直接红并给出原因，不做静默跳过——假绿比红更危险。
/// </summary>
[Trait("Category", "Integration")]
public sealed class UserStoreTests
{
    private static async Task<Database> RequireMongoAsync()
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
            Assert.Fail($"MongoDB 不可达（127.0.0.1:27017）：{ex.Message}——集成用例需要本地 MongoDB 服务。");
            throw; // Assert.Fail 必抛；此行仅为满足编译器。
        }
    }

    /// <summary>每次用随机用户名 + finally 清理，不在库里留下测试垃圾、也不与演示账号冲突。</summary>
    private static string UniqueUsername() => "t_" + Guid.NewGuid().ToString("N")[..12];

    private static UserRecord NewUser(string username) => new()
    {
        Username = username,
        PasswordHash = "pbkdf2$10000$X52Ck5RqWH+wMQYIrx/sxw==$BOvyliuAauNfFyRZfx7VPEnQoNjkLC0S0XZixm/Zwp8=",
        Nickname = "存储层测试",
        CreatedAt = DateTime.UtcNow,
    };

    [Fact]
    public async Task 插入后按用户名可查_字段与userId口径一致()
    {
        var (store, handle, username) = await WithCleanupAsync();
        await using var _ = handle;

        var found = await store.FindByUsernameAsync(username);

        Assert.NotNull(found);
        Assert.Equal("存储层测试", found!.Nickname);
        Assert.Equal(NewUser(username).PasswordHash, found.PasswordHash);
        // userId 对外形态：24 位小写十六进制（M1.md §〇 的口径）。
        Assert.Matches("^[0-9a-f]{24}$", found.UserId);
    }

    [Fact]
    public async Task 重复用户名撞唯一索引_抛UsernameTaken()
    {
        // 注意不能用 WithCleanupAsync：它预插了同用户名文档，这里要自己插两次来模拟并发注册。
        var (store, handle, username) = await WithEmptyAsync();
        await using var _ = handle;

        await store.InsertAsync(NewUser(username));

        // 并发注册同名时只有唯一索引能兜底；这里模拟第二次插入走到 E11000。
        await Assert.ThrowsAsync<UsernameTakenException>(
            () => store.InsertAsync(NewUser(username)));
    }

    [Fact]
    public async Task 不存在的用户_返回Null()
    {
        var database = await RequireMongoAsync();
        var store = new MongoUserStore(database.ServerDb);

        Assert.Null(await store.FindByUsernameAsync($"t_{Guid.NewGuid():N}"[..15]));
    }

    [Fact]
    public async Task TouchLastLogin_刷新最近登录时间()
    {
        var (store, handle, username) = await WithCleanupAsync();
        await using var _ = handle;

        var before = await store.FindByUsernameAsync(username);
        Assert.Null(before!.LastLoginAt);

        var now = DateTime.UtcNow;
        await store.TouchLastLoginAsync(username, now);

        var after = await store.FindByUsernameAsync(username);
        Assert.NotNull(after!.LastLoginAt);
        // Mongo 存 UTC，允许毫秒级截断与少量时钟偏差。
        Assert.True((after.LastLoginAt.Value - now).Duration() < TimeSpan.FromSeconds(5),
            $"lastLoginAt 应接近 {now:O}，实际 {after.LastLoginAt:O}");
    }

    /// <summary>建 store + 插入初始文档；Dispose 时清理本次测试插入的文档。</summary>
    private static async Task<(IUserStore Store, CleanupHandle Handle, string Username)> WithCleanupAsync()
    {
        var (store, handle, username) = await WithEmptyAsync();
        await store.InsertAsync(NewUser(username));
        return (store, handle, username);
    }

    /// <summary>只建 store 与清理句柄，不插入任何文档——由用例自己控制插入次数。</summary>
    private static async Task<(IUserStore Store, CleanupHandle Handle, string Username)> WithEmptyAsync()
    {
        var database = await RequireMongoAsync();
        var users = database.ServerDb.GetCollection<UserRecord>("users");
        var username = UniqueUsername();
        var store = new MongoUserStore(database.ServerDb);
        return (store, new CleanupHandle(users, username, database), username);
    }

    /// <summary>测试期间持有的资源与清理动作。</summary>
    internal readonly struct CleanupHandle(IMongoCollection<UserRecord> users, string username, Database database)
        : IAsyncDisposable
    {
        public async ValueTask DisposeAsync()
        {
            // 只删本次测试自己插的文档，绝不触碰演示账号与其他数据。
            await users.DeleteManyAsync(
                Builders<UserRecord>.Filter.Eq(u => u.Username, username));
            database.Dispose();
        }
    }
}
