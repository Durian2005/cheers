using System.Text.Json;
using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 登录处理单测。核心安全断言：**不存在与密码错的响应必须逐字符相同**——
/// 直接比较序列化后的 JSON 串，任何文案或字段顺序漂移都会红。
/// </summary>
public sealed class LoginHandlerTests
{
    private const string TestPassword = "Test#12345";

    private static Login NewLogin(string username, string? stage1 = null)
    {
        // 用例里写的是可读名，真正落库/登录的是编号；派生与提交必须用同一串，
        // 否则 stage1 的确定性盐对不上，任何"密码明明没错"的用例都会红。
        var account = TestAccounts.Number(username);
        return new(account, stage1 ?? PasswordHasherTests.DeriveStage1(account, TestPassword));
    }

    [Fact]
    public async Task 正确登录_回Ok与token与userId口径()
    {
        var store = new FakeUserStore();
        var issuer = new TokenIssuer();
        _ = await RegisterHandler.HandleAsync(store, new Register(
            TestAccounts.Number("grace_1"), PasswordHasherTests.DeriveStage1(TestAccounts.Number("grace_1"), TestPassword), "格蕾丝"));

        var result = await LoginHandler.HandleAsync(store, issuer, NewLogin("grace_1"));

        var ok = Assert.IsType<LoginOk>(result);
        Assert.Matches("^[0-9a-f]{24}$", ok.UserId);
        Assert.Matches("^[0-9a-f]{64}$", ok.Token);           // 32 字节 → 64 小写 hex
        Assert.Equal("格蕾丝", ok.Nickname);
        Assert.Null(ok.Avatar);
        // 编号必须回显：它是用户唯一能对外报出的身份，而 userId 是 ObjectId（看等于看乱码）。
        // 这条断言存在的意义就是防止哪天有人"清理"掉这个字段。
        Assert.Equal(TestAccounts.Number("grace_1"), ok.Username);
        Assert.True(AccountNumber.IsValid(ok.Username!));
        Assert.Equal(1, store.TouchCalls);                     // lastLoginAt 已刷新
        Assert.True(issuer.TryGetUserId(ok.Token, out var owner));
        Assert.Equal(ok.UserId, owner);                        // token 登记归属
    }

    [Fact]
    public async Task 不存在与密码错与垃圾输入_三个响应逐字符相同()
    {
        var store = new FakeUserStore();
        _ = await RegisterHandler.HandleAsync(store, new Register(
            TestAccounts.Number("hank_1"), PasswordHasherTests.DeriveStage1(TestAccounts.Number("hank_1"), TestPassword), "汉克"));

        // 三条路径：真用户 + 错口令 / 没这个用户 + 合法格式的哈希 / 没用户 + 垃圾输入
        var wrongPassword = await LoginHandler.HandleAsync(
            store, new TokenIssuer(), NewLogin("hank_1", PasswordHasherTests.DeriveStage1(TestAccounts.Number("hank_1"), "Wrong#999")));
        var noSuchUser = await LoginHandler.HandleAsync(
            store, new TokenIssuer(), NewLogin("nobody_1"));
        var garbage = await LoginHandler.HandleAsync(
            store, new TokenIssuer(), NewLogin("nobody_2", "not-a-hash"));

        foreach (var result in new[] { wrongPassword, noSuchUser, garbage })
        {
            var err = Assert.IsType<LoginErr>(result);
            Assert.Equal(ErrorCodes.BadCredentials, err.Code);
        }

        // 逐字符相同（FR-A2：不泄露用户存在性）。序列化用编解码器的同一套 options。
        var expected = JsonSerializer.Serialize(wrongPassword, MessageCodec.JsonOptions);
        Assert.Equal(expected, JsonSerializer.Serialize(noSuchUser, MessageCodec.JsonOptions));
        Assert.Equal(expected, JsonSerializer.Serialize(garbage, MessageCodec.JsonOptions));
    }

    [Fact]
    public async Task 落库串损坏_按密码错处理而不抛异常()
    {
        // 存储层数据坏了是故障，但绝不能把堆栈/异常形态泄露给对端。
        var store = new CorruptedStore();

        var result = await LoginHandler.HandleAsync(store, new TokenIssuer(), NewLogin("ivy_1"));

        var err = Assert.IsType<LoginErr>(result);
        Assert.Equal(ErrorCodes.BadCredentials, err.Code);
    }

    [Fact]
    public async Task 已绑定连接再登录_回1003且不触碰存储()
    {
        var store = new FakeUserStore();

        var result = await LoginHandler.HandleAsync(
            store, new TokenIssuer(), NewLogin("jack_1"), boundUserId: "5f1a2b3c4d5e6f708192a3b4");

        var err = Assert.IsType<LoginErr>(result);
        Assert.Equal(ErrorCodes.InvalidToken, err.Code);
        Assert.Equal(0, store.InsertCalls);
    }

    [Fact]
    public async Task 同一用户两次登录_签发的token不同()
    {
        var store = new FakeUserStore();
        _ = await RegisterHandler.HandleAsync(store, new Register(
            TestAccounts.Number("kate_1"), PasswordHasherTests.DeriveStage1(TestAccounts.Number("kate_1"), TestPassword), "凯特"));

        var first = Assert.IsType<LoginOk>(await LoginHandler.HandleAsync(store, new TokenIssuer(), NewLogin("kate_1")));
        var second = Assert.IsType<LoginOk>(await LoginHandler.HandleAsync(store, new TokenIssuer(), NewLogin("kate_1")));

        Assert.NotEqual(first.Token, second.Token);
    }

    /// <summary>所有账号的落库串都是损坏格式——模拟服务端数据被破坏的场景。</summary>
    private sealed class CorruptedStore : IUserStore
    {
        public Task<UserRecord?> FindByUsernameAsync(string username, CancellationToken cancellationToken = default)
            => Task.FromResult<UserRecord?>(new UserRecord
            {
                Username = username,
                PasswordHash = "corrupted-data",
                Nickname = "坏数据",
                CreatedAt = DateTime.UtcNow,
            });

        public Task InsertAsync(UserRecord user, CancellationToken cancellationToken = default) => Task.CompletedTask;

        /// <summary>本 fake 只服务登录路径；取号走到这里是用例写错了，直接暴露。</summary>
        public Task<long> NextUserSequenceAsync(int year, CancellationToken cancellationToken = default)
            => throw new NotSupportedException("CorruptedStore 不参与取号用例");

        public Task TouchLastLoginAsync(string username, DateTime at, CancellationToken cancellationToken = default)
            => Task.CompletedTask;

        /// <summary>本 fake 只服务登录路径；改密码走到这里是用例写错了，直接暴露。</summary>
        public Task<bool> UpdatePasswordAsync(
            string userId, string passwordHash, CancellationToken cancellationToken = default)
            => throw new NotSupportedException("CorruptedStore 不参与改密码用例");

        /// <summary>本 fake 只服务登录路径；搜索与按 id 查走到这里是用例写错了，直接暴露。</summary>
        public Task<IReadOnlyList<UserRecord>> SearchByUsernamePrefixAsync(
            string keyword,
            int limit,
            CancellationToken cancellationToken = default)
            => throw new NotSupportedException("CorruptedStore 不参与搜索用例");

        /// <inheritdoc/>
        public Task<UserRecord?> FindByUserIdAsync(string userId, CancellationToken cancellationToken = default)
            => throw new NotSupportedException("CorruptedStore 不参与按 id 查询用例");

        /// <inheritdoc/>
        public Task<IReadOnlyList<UserRecord>> FindByIdsAsync(
            IReadOnlyCollection<string> userIds,
            CancellationToken cancellationToken = default)
            => throw new NotSupportedException("CorruptedStore 不参与按 id 查询用例");

        /// <inheritdoc/>
        public Task<UserRecord?> UpdateProfileAsync(
            string userId,
            string? nickname,
            string? signature,
            string? avatar,
            CancellationToken cancellationToken = default)
            => throw new NotSupportedException("CorruptedStore 不参与资料更新用例");
    }
}
