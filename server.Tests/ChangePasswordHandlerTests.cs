using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 改密码（74 → 75）。三条边界各有用例：格式非法不碰库、新旧相同要拒、
/// 旧密码错要回 1001 且库不变；成功的定义是**新密码能验、旧密码不能验**。
/// 撤销 token 的语义在 <see cref="TokenIssuerTests"/> 里单独测。
/// </summary>
public sealed class ChangePasswordHandlerTests
{
    private const string OldPassword = "Old#12345";
    private const string NewPassword = "New#67890";

    [Fact]
    public async Task 改密码成功_新密码可验旧密码失效()
    {
        var (store, userId, account) = await SeedAsync("chpw_ok");
        var oldStage1 = PasswordHasherTests.DeriveStage1(account, OldPassword);
        var newStage1 = PasswordHasherTests.DeriveStage1(account, NewPassword);

        var result = await ChangePasswordHandler.HandleAsync(
            store, userId, new ChangePassword(oldStage1, newStage1));

        Assert.True(result.Ok);
        Assert.Null(result.Code);
        Assert.Null(result.Message);

        var stored = await store.FindByUserIdAsync(userId);
        Assert.NotNull(stored);
        Assert.True(PasswordHasher.Verify(newStage1, stored!.PasswordHash));
        Assert.False(PasswordHasher.Verify(oldStage1, stored.PasswordHash));
    }

    [Fact]
    public async Task 旧密码错_回1001且库不变()
    {
        var (store, userId, account) = await SeedAsync("chpw_wrong_old");
        var before = (await store.FindByUserIdAsync(userId))!.PasswordHash;

        // 用另一个密码派生的 stage1 冒充旧密码：盐一样，只有密码不同。
        var wrongOld = PasswordHasherTests.DeriveStage1(account, "Wrong#12345");
        var newStage1 = PasswordHasherTests.DeriveStage1(account, NewPassword);

        var result = await ChangePasswordHandler.HandleAsync(
            store, userId, new ChangePassword(wrongOld, newStage1));

        Assert.False(result.Ok);
        Assert.Equal(ErrorCodes.BadCredentials, result.Code);
        Assert.Equal(before, (await store.FindByUserIdAsync(userId))!.PasswordHash);
    }

    [Fact]
    public async Task 新旧密码相同_回1007且库不变()
    {
        var (store, userId, account) = await SeedAsync("chpw_same");
        var stage1 = PasswordHasherTests.DeriveStage1(account, OldPassword);
        var before = (await store.FindByUserIdAsync(userId))!.PasswordHash;

        var result = await ChangePasswordHandler.HandleAsync(
            store, userId, new ChangePassword(stage1, stage1));

        Assert.False(result.Ok);
        Assert.Equal(ErrorCodes.InvalidInput, result.Code);
        Assert.Equal(before, (await store.FindByUserIdAsync(userId))!.PasswordHash);
    }

    [Fact]
    public async Task 格式非法_回1007且完全没碰库()
    {
        var (store, userId, _) = await SeedAsync("chpw_bad_format");
        var callsBefore = store.FindByIdCalls;

        var result = await ChangePasswordHandler.HandleAsync(
            store, userId, new ChangePassword("not-a-hash", "also-not-a-hash"));

        Assert.False(result.Ok);
        Assert.Equal(ErrorCodes.InvalidInput, result.Code);

        // 关键断言：垃圾请求连查询都没发起——否则每个畸形包都能换来一次库操作。
        Assert.Equal(callsBefore, store.FindByIdCalls);
    }

    [Fact]
    public async Task 账号不存在_回1003()
    {
        var store = new FakeUserStore();
        var account = TestAccounts.Number("chpw_ghost");
        var oldStage1 = PasswordHasherTests.DeriveStage1(account, OldPassword);
        var newStage1 = PasswordHasherTests.DeriveStage1(account, NewPassword);

        var result = await ChangePasswordHandler.HandleAsync(
            store, "000000000000000000000000", new ChangePassword(oldStage1, newStage1));

        Assert.False(result.Ok);
        Assert.Equal(ErrorCodes.InvalidToken, result.Code);
    }

    /// <summary>建一个已注册账号，返回存储、userId 与账号编号。</summary>
    private static async Task<(FakeUserStore Store, string UserId, string Account)> SeedAsync(string name)
    {
        var store = new FakeUserStore();
        var account = TestAccounts.Number(name);
        var record = new UserRecord
        {
            Username = account,
            PasswordHash = PasswordHasher.SecondHash(
                PasswordHasherTests.DeriveStage1(account, OldPassword)),
            Nickname = "改密测试",
            CreatedAt = DateTime.UtcNow,
        };

        await store.InsertAsync(record);
        return (store, record.UserId, account);
    }
}
