using MongoDB.Driver;
using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 注册处理真库冒烟：handler 接 MongoUserStore，落库值必须是二次哈希格式。
/// 打 Category=Integration：CI 与本地都在有 MongoDB 的环境下必跑（口径同 UserStoreTests）。
/// </summary>
[Trait("Category", "Integration")]
public sealed class RegisterHandlerIntegrationTests
{
    private const string TestPassword = "Test#12345";

    [Fact]
    public async Task 注册_真库可查且为二次哈希格式()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        var store = new MongoUserStore(database.ServerDb);
        var username = MongoTestSupport.UniqueAccountNumber();
        try
        {
            var stage1 = PasswordHasherTests.DeriveStage1(username, TestPassword);

            var result = await RegisterHandler.HandleAsync(store, new Register(username, stage1, "集成测试"));

            Assert.True(result.Ok);
            Assert.Null(result.Code);

            var found = await store.FindByUsernameAsync(username);
            Assert.NotNull(found);
            // 三个关键点：不是原串、二次哈希可验证、字段按 data-model §2.1 缺省。
            Assert.NotEqual(stage1, found!.PasswordHash);
            Assert.True(PasswordHasher.Verify(stage1, found.PasswordHash));
            Assert.Equal("集成测试", found.Nickname);
            Assert.Null(found.Avatar);
            Assert.Null(found.Signature);
        }
        finally
        {
            // 只删本次测试自己插的文档，绝不触碰演示账号与其他数据。
            var filter = Builders<UserRecord>.Filter.Eq(u => u.Username, username);
            await database.ServerDb.GetCollection<UserRecord>("users").DeleteManyAsync(filter);
            database.Dispose();
        }
    }

    [Fact]
    public async Task 重复注册_真库回1002()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        var store = new MongoUserStore(database.ServerDb);
        var username = MongoTestSupport.UniqueAccountNumber();
        try
        {
            var stage1 = PasswordHasherTests.DeriveStage1(username, TestPassword);
            var first = await RegisterHandler.HandleAsync(store, new Register(username, stage1, "集成测试"));
            var second = await RegisterHandler.HandleAsync(store, new Register(username, stage1, "集成测试"));

            Assert.True(first.Ok);
            Assert.False(second.Ok);
            Assert.Equal(ErrorCodes.UsernameTaken, second.Code);
        }
        finally
        {
            var filter = Builders<UserRecord>.Filter.Eq(u => u.Username, username);
            await database.ServerDb.GetCollection<UserRecord>("users").DeleteManyAsync(filter);
            database.Dispose();
        }
    }
}
