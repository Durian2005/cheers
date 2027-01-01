using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 登录处理真库冒烟。核心是演示账号端到端证据：C# 复算的客户端派生串（T1.0 的确定性盐方案）
/// 对真库里的落库值（T1.0 重播种的常量）验证通过——任何一侧哈希参数漂移这条都会红。
/// 打 Category=Integration：CI 与本地都在有 MongoDB 的环境下必跑（CI 由 start-mongodb 拉起）。
/// </summary>
[Trait("Category", "Integration")]
public sealed class LoginHandlerIntegrationTests
{
    [Fact]
    public async Task 演示账号真库登录成功()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        var store = new MongoUserStore(database.ServerDb);
        var issuer = new TokenIssuer();
        try
        {
            var stage1 = PasswordHasherTests.DeriveStage1("202609001", "Demo#2026");

            // 演示账号（202609001 / `Demo#2026`）在 init-db.js 里以确定性常量播种；
            // 这里自己播种而不是依赖脚本跑过：测试不该依赖外部脚本的执行次序。
            //
            // 编号改版后演示账号也带号了（`202609001`，9 万段避开正常分配），
            // "编号体系上线前那种非编号账号仍能登录"的兼容性由
            // `AllocAccountHandlerTests.归一化_只对编号形态转大写` 覆盖——那条不需要真库。
            if (await store.FindByUsernameAsync("202609001") is null)
            {
                await store.InsertAsync(new UserRecord
                {
                    Username = "202609001",
                    Nickname = "演示甲",
                    PasswordHash = PasswordHasher.SecondHash(stage1),
                    CreatedAt = DateTime.UtcNow,
                });
            }

            var result = await LoginHandler.HandleAsync(store, issuer, new Login("202609001", stage1));

            var ok = Assert.IsType<LoginOk>(result);
            Assert.Equal("演示甲", ok.Nickname);
            Assert.Matches("^[0-9a-f]{24}$", ok.UserId);
            Assert.Matches("^[0-9a-f]{64}$", ok.Token);
        }
        finally
        {
            database.Dispose();
        }
    }

    [Fact]
    public async Task 注册后登录与错口令拒绝_真库链路()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        var store = new MongoUserStore(database.ServerDb);
        var issuer = new TokenIssuer();
        var username = MongoTestSupport.UniqueAccountNumber();
        try
        {
            var registerResult = await RegisterHandler.HandleAsync(store, new Register(
                username, PasswordHasherTests.DeriveStage1(username, "Test#12345"), "链路测试"));
            Assert.True(registerResult.Ok);

            var ok = Assert.IsType<LoginOk>(await LoginHandler.HandleAsync(
                store, issuer, new Login(username, PasswordHasherTests.DeriveStage1(username, "Test#12345"))));

            var wrong = Assert.IsType<LoginErr>(await LoginHandler.HandleAsync(
                store, new TokenIssuer(),
                new Login(username, PasswordHasherTests.DeriveStage1(username, "Wrong#999"))));
            Assert.Equal(ErrorCodes.BadCredentials, wrong.Code);
        }
        finally
        {
            var filter = MongoDB.Driver.Builders<UserRecord>.Filter.Eq(u => u.Username, username);
            await database.ServerDb.GetCollection<UserRecord>("users").DeleteManyAsync(filter);
            database.Dispose();
        }
    }
}
