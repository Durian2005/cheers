using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 登录处理真库冒烟。核心是演示账号端到端证据：C# 复算的客户端派生串（T1.0 的确定性盐方案）
/// 对真库里的落库值（T1.0 重播种的常量）验证通过——任何一侧哈希参数漂移这条都会红。
/// 打 Category=Integration，CI 过滤、本地必跑。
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
            var stage1 = PasswordHasherTests.DeriveStage1("demo_a", "Demo#2026");

            // 演示账号是编号体系上线**之前**的历史账号（`demo_a` 不是 `U-年份-序号` 形态）。
            // 这里自己播种而不是依赖 init-db.js 跑过：测试不该依赖外部脚本的执行次序；
            // 顺带把「旧账号名仍能登录」这条兼容性钉住——归一化只对编号形态转大写，
            // 若哪天改成一律 ToUpperInvariant，`demo_a` 会变成 `DEMO_A` 查不到，这条立刻红。
            if (await store.FindByUsernameAsync("demo_a") is null)
            {
                await store.InsertAsync(new UserRecord
                {
                    Username = "demo_a",
                    Nickname = "演示甲",
                    PasswordHash = PasswordHasher.SecondHash(stage1),
                    CreatedAt = DateTime.UtcNow,
                });
            }

            var result = await LoginHandler.HandleAsync(store, issuer, new Login("demo_a", stage1));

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
