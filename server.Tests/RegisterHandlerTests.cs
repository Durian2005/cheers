using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 内存 fake：唯一性靠字典模拟。撞名抛 <see cref="UsernameTakenException"/>，
/// 与 MongoUserStore 撞 E11000 时的行为完全一致——处理器对两者的响应路径必须相同。
/// 记录调用次数，让「格式非法不碰库」「重名友好路径不发起插入」可断言。
/// </summary>
internal sealed class FakeUserStore : IUserStore
{
    private readonly Dictionary<string, UserRecord> _users = [];

    /// <summary>按年分段的内存计数器，模拟 `counters` 集合的 `$inc`。</summary>
    private readonly Dictionary<int, long> _sequences = [];

    /// <summary>分配序号：与真库同一段语义——按年独立、从 1 起、只增不减。</summary>
    public Task<long> NextUserSequenceAsync(int year, CancellationToken cancellationToken = default)
    {
        _sequences[year] = _sequences.TryGetValue(year, out var current) ? current + 1 : 1;
        return Task.FromResult(_sequences[year]);
    }

    public int InsertCalls { get; private set; }

    public int TouchCalls { get; private set; }

    public Task<UserRecord?> FindByUsernameAsync(string username, CancellationToken cancellationToken = default)
        => Task.FromResult(_users.TryGetValue(username, out var user) ? user : null);

    /// <summary>按 id 查的次数。用来断言「格式非法/未改密码」这类请求根本没碰库。</summary>
    public int FindByIdCalls { get; private set; }

    /// <summary>按 id 查：遍历值即可，fake 只装几十个账号。</summary>
    public Task<UserRecord?> FindByUserIdAsync(string userId, CancellationToken cancellationToken = default)
    {
        FindByIdCalls++;
        return Task.FromResult(_users.Values.FirstOrDefault(u => string.Equals(u.UserId, userId, StringComparison.Ordinal)));
    }

    /// <inheritdoc/>
    public Task<bool> UpdatePasswordAsync(
        string userId,
        string passwordHash,
        CancellationToken cancellationToken = default)
    {
        var user = _users.Values.FirstOrDefault(u => string.Equals(u.UserId, userId, StringComparison.Ordinal));
        if (user is null)
        {
            return Task.FromResult(false);
        }

        user.PasswordHash = passwordHash;
        return Task.FromResult(true);
    }

    /// <inheritdoc/>
    public Task<IReadOnlyList<UserRecord>> FindByIdsAsync(
        IReadOnlyCollection<string> userIds,
        CancellationToken cancellationToken = default)
    {
        var wanted = new HashSet<string>(userIds, StringComparer.Ordinal);
        IReadOnlyList<UserRecord> found = _users.Values
            .Where(u => wanted.Contains(u.UserId))
            .ToList();

        return Task.FromResult(found);
    }

    public Task InsertAsync(UserRecord user, CancellationToken cancellationToken = default)
    {
        InsertCalls++;

        // 真库由驱动分配 _id；fake 必须自己分配，否则所有账号的 UserId 都会是
        // ObjectId.Empty 的字符串形态（全零），搜索结果里就分不出谁是谁。
        if (user.Id == MongoDB.Bson.ObjectId.Empty)
        {
            user.Id = MongoDB.Bson.ObjectId.GenerateNewId();
        }

        if (!_users.TryAdd(user.Username, user))
        {
            throw new UsernameTakenException(user.Username);
        }

        return Task.CompletedTask;
    }

    public Task TouchLastLoginAsync(string username, DateTime at, CancellationToken cancellationToken = default)
    {
        TouchCalls++;
        return Task.CompletedTask;
    }

    /// <summary>资料更新调用次数，用于断言"校验失败时一次库都不碰"。</summary>
    public int UpdateProfileCalls { get; private set; }

    /// <inheritdoc/>
    public Task<UserRecord?> UpdateProfileAsync(
        string userId,
        string? nickname,
        string? signature,
        string? avatar,
        CancellationToken cancellationToken = default)
    {
        UpdateProfileCalls++;

        var user = _users.Values.FirstOrDefault(u => string.Equals(u.UserId, userId, StringComparison.Ordinal));
        if (user is null)
        {
            return Task.FromResult<UserRecord?>(null);
        }

        // 与真库同语义：null 表示这一项不动。
        if (nickname is not null)
        {
            user.Nickname = nickname;
        }

        if (signature is not null)
        {
            user.Signature = signature;
        }

        if (avatar is not null)
        {
            user.Avatar = avatar;
        }

        return Task.FromResult<UserRecord?>(user);
    }

    /// <summary>按用户名前缀搜索，精确匹配排最前——与 <c>MongoUserStore</c> 的排序口径一致。</summary>
    public Task<IReadOnlyList<UserRecord>> SearchByUsernamePrefixAsync(
        string keyword,
        int limit,
        CancellationToken cancellationToken = default)
    {
        var matches = _users.Values
            .Where(u => u.Username.StartsWith(keyword, StringComparison.Ordinal))
            .OrderByDescending(u => string.Equals(u.Username, keyword, StringComparison.Ordinal))
            .ThenBy(u => u.Username, StringComparer.Ordinal)
            .Take(limit)
            .ToList();

        return Task.FromResult<IReadOnlyList<UserRecord>>(matches);
    }
}

/// <summary>注册处理单测：handler 只依赖 <see cref="IUserStore"/>，全部用例不打真库。</summary>
public sealed class RegisterHandlerTests
{
    private const string TestPassword = "Test#12345";

    private static Register NewRegister(string username, string nickname = "测试昵称", string? stage1 = null)
    {
        // 注册只接受编号形态，用例里的可读名在这里统一换成编号（同一名字同一编号）。
        var account = TestAccounts.Number(username);
        return new(account, stage1 ?? PasswordHasherTests.DeriveStage1(account, TestPassword), nickname);
    }

    [Fact]
    public async Task 注册成功_落库为二次哈希且可验证()
    {
        var store = new FakeUserStore();
        var stage1 = PasswordHasherTests.DeriveStage1(TestAccounts.Number("alice_1"), TestPassword);

        var result = await RegisterHandler.HandleAsync(store, NewRegister(TestAccounts.Number("alice_1"), stage1: stage1));

        Assert.True(result.Ok);
        Assert.Null(result.Code);
        Assert.Null(result.Message);

        var stored = await store.FindByUsernameAsync(TestAccounts.Number("alice_1"));
        Assert.NotNull(stored);
        // 落库的绝不是客户端发来的原串（data-model §5：拿到库也换不到登录态）。
        Assert.NotEqual(stage1, stored!.PasswordHash);
        Assert.True(PasswordHasher.Verify(stage1, stored.PasswordHash));
        // createdAt 是服务端时钟；avatar/signature 注册阶段恒为空。
        Assert.True((stored.CreatedAt - DateTime.UtcNow).Duration() < TimeSpan.FromSeconds(5));
        Assert.Null(stored.Avatar);
        Assert.Null(stored.Signature);
    }

    [Fact]
    public async Task 注册成功_昵称trim生效()
    {
        var store = new FakeUserStore();

        _ = await RegisterHandler.HandleAsync(store, NewRegister(TestAccounts.Number("bob_1"), nickname: "  鲍勃  "));

        var stored = await store.FindByUsernameAsync(TestAccounts.Number("bob_1"));
        Assert.Equal("鲍勃", stored!.Nickname);
    }

    [Fact]
    public async Task 重名_回1002_友好路径不发起插入()
    {
        var store = new FakeUserStore();
        _ = await RegisterHandler.HandleAsync(store, NewRegister(TestAccounts.Number("carol_1")));

        var result = await RegisterHandler.HandleAsync(store, NewRegister(TestAccounts.Number("carol_1")));

        Assert.False(result.Ok);
        Assert.Equal(ErrorCodes.UsernameTaken, result.Code);
        Assert.Equal(1, store.InsertCalls); // 第二次在查询就被挡下，没有发起插入
    }

    [Fact]
    public async Task 并发撞唯一索引_同样回1002()
    {
        // 绕过友好路径：先手工塞入同名记录，再让 handler 走「查询未见 → 插入撞索引」。
        // 并发注册同名时两个请求都能通过查询，只有索引兜底能保证只成功一个。
        var store = new FakeUserStore();
        await store.InsertAsync(new UserRecord
        {
            Username = TestAccounts.Number("dave_1"),
            PasswordHash = "pbkdf2$10000$X52Ck5RqWH+wMQYIrx/sxw==$BOvyliuAauNfFyRZfx7VPEnQoNjkLC0S0XZixm/Zwp8=",
            Nickname = "先到者",
            CreatedAt = DateTime.UtcNow,
        });
        // 让查询"看不到"已存在的记录，模拟查询与插入之间另一请求抢先落库的窗口。
        var handlerStore = new OverwritingStore(store);

        var result = await RegisterHandler.HandleAsync(
            handlerStore, NewRegister(TestAccounts.Number("dave_1"), stage1: PasswordHasherTests.DeriveStage1(TestAccounts.Number("dave_1"), TestPassword)));

        Assert.False(result.Ok);
        Assert.Equal(ErrorCodes.UsernameTaken, result.Code);
    }

    [Theory]
    [InlineData("ab")]                        // 太短
    [InlineData("abcdefghijklmnopqrstuv")]    // 太长（22 位）
    [InlineData("含中文的名字")]                 // 字符集外
    [InlineData("has space")]                 // 字符集外
    [InlineData("")]                          // 空
    public async Task 用户名非法_回1007且不碰库(string username)
    {
        var store = new FakeUserStore();

        var result = await RegisterHandler.HandleAsync(store, new Register(
            username, PasswordHasherTests.DeriveStage1(username, TestPassword), "测试昵称"));

        Assert.False(result.Ok);
        Assert.Equal(ErrorCodes.InvalidInput, result.Code);
        Assert.Equal(0, store.InsertCalls);
    }

    [Theory]
    [InlineData("")]                          // trim 后为空
    [InlineData("   ")]                       // 全空白
    [InlineData("昵称超长测试用例这个字符串必须正好超过二十四个字符的长度限制")] // 30 字符
    public async Task 昵称非法_回1007(string nickname)
    {
        var store = new FakeUserStore();

        var result = await RegisterHandler.HandleAsync(store, NewRegister(TestAccounts.Number("erin_1"), nickname: nickname));

        Assert.False(result.Ok);
        Assert.Equal(ErrorCodes.InvalidInput, result.Code);
        Assert.Equal(0, store.InsertCalls);
    }

    [Theory]
    [InlineData("not-a-hash")]
    [InlineData("pbkdf2$1000$X52Ck5RqWH+wMQYIrx/sxw==$BOvyliuAauNfFyRZfx7VPEnQoNjkLC0S0XZixm/Zwp8=")] // 迭代低于下限
    [InlineData("pbkdf2$10000$c2FsdA==$aGFzaA==")]                                                    // 盐/哈希长度不对
    public async Task 哈希格式非法_回1007(string stage1)
    {
        var store = new FakeUserStore();

        var result = await RegisterHandler.HandleAsync(store, NewRegister(TestAccounts.Number("frank_1"), stage1: stage1));

        Assert.False(result.Ok);
        Assert.Equal(ErrorCodes.InvalidInput, result.Code);
        Assert.Equal(0, store.InsertCalls);
    }

    /// <summary>
    /// 查询永远返回「不存在」，插入走真存储——用最小手段复现
    /// 「查询通过后、插入前，另一请求抢先落库」的并发窗口。
    /// </summary>
    private sealed class OverwritingStore(FakeUserStore inner) : IUserStore
    {
        public Task<UserRecord?> FindByUsernameAsync(string username, CancellationToken cancellationToken = default)
            => Task.FromResult<UserRecord?>(null);

        public Task InsertAsync(UserRecord user, CancellationToken cancellationToken = default)
            => inner.InsertAsync(user, cancellationToken);

        /// <summary>取号与并发注册窗口无关，直接委托。</summary>
        public Task<long> NextUserSequenceAsync(int year, CancellationToken cancellationToken = default)
            => inner.NextUserSequenceAsync(year, cancellationToken);

        public Task TouchLastLoginAsync(string username, DateTime at, CancellationToken cancellationToken = default)
            => inner.TouchLastLoginAsync(username, at, cancellationToken);

        /// <summary>搜索与并发注册窗口无关，直接委托真实 fake，避免出现「假中的假」。</summary>
        public Task<IReadOnlyList<UserRecord>> SearchByUsernamePrefixAsync(
            string keyword,
            int limit,
            CancellationToken cancellationToken = default)
            => inner.SearchByUsernamePrefixAsync(keyword, limit, cancellationToken);

        /// <inheritdoc/>
        public Task<UserRecord?> FindByUserIdAsync(string userId, CancellationToken cancellationToken = default)
            => inner.FindByUserIdAsync(userId, cancellationToken);

        /// <summary>改密码与并发注册窗口无关，直接委托。</summary>
        public Task<bool> UpdatePasswordAsync(
            string userId, string passwordHash, CancellationToken cancellationToken = default)
            => inner.UpdatePasswordAsync(userId, passwordHash, cancellationToken);

        /// <inheritdoc/>
        public Task<IReadOnlyList<UserRecord>> FindByIdsAsync(
            IReadOnlyCollection<string> userIds,
            CancellationToken cancellationToken = default)
            => inner.FindByIdsAsync(userIds, cancellationToken);

        /// <summary>资料更新与并发注册窗口无关，直接委托。</summary>
        public Task<UserRecord?> UpdateProfileAsync(
            string userId,
            string? nickname,
            string? signature,
            string? avatar,
            CancellationToken cancellationToken = default)
            => inner.UpdateProfileAsync(userId, nickname, signature, avatar, cancellationToken);
    }
}
