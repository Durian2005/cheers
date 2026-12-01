using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 发送好友申请：格式校验、目标存在性、四种关系拦截、重复申请幂等。
/// </summary>
/// <remarks>
/// 每个失败分支都断言「没有落库」——只验错误码不验副作用的话，
/// 「先插库再校验」这类顺序错误会漏过去。
/// </remarks>
public sealed class FriendAddHandlerTests
{
    /// <summary>一套已注册的用户 + 空关系表。</summary>
    private sealed class Fixture
    {
        public FakeUserStore Users { get; } = new();

        public FakeFriendStore Friends { get; } = new();

        public UserRecord Me { get; private set; } = null!;

        public UserRecord Target { get; private set; } = null!;

        public static async Task<Fixture> CreateAsync()
        {
            var fixture = new Fixture();
            fixture.Me = await AddUserAsync(fixture.Users, "add_me", "我");
            fixture.Target = await AddUserAsync(fixture.Users, "add_target", "对方");
            return fixture;
        }

        public Task<FriendAddOutcome> AddAsync(string? toUserId = null, string note = "")
            => FriendAddHandler.HandleAsync(
                Users,
                Friends,
                new FriendAdd(toUserId ?? Target.UserId, note),
                Me.UserId);

        public static Task<FriendAddOutcome> AddAsAsync(
            FakeUserStore users,
            FakeFriendStore friends,
            string viewerId,
            string toUserId,
            string note = "")
            => FriendAddHandler.HandleAsync(users, friends, new FriendAdd(toUserId, note), viewerId);
    }

    private static async Task<UserRecord> AddUserAsync(FakeUserStore store, string username, string nickname)
    {
        var user = new UserRecord
        {
            Username = username,
            Nickname = nickname,
            PasswordHash = "pbkdf2$10000$AAAA$BBBB",
            CreatedAt = DateTime.UtcNow,
        };

        await store.InsertAsync(user);
        return user;
    }

    private static FriendAddResult AssertFailure(FriendAddOutcome outcome, ushort expectedCode)
    {
        var result = Assert.IsType<FriendAddResult>(outcome.Response);
        Assert.False(result.Ok);
        Assert.Equal(expectedCode, result.Code);
        Assert.Null(outcome.Notification);
        return result;
    }

    [Fact]
    public async Task 正常申请_落库并带昵称与验证消息推送()
    {
        var fixture = await Fixture.CreateAsync();

        var outcome = await fixture.AddAsync(note: "  我是隔壁班的  ");

        var result = Assert.IsType<FriendAddResult>(outcome.Response);
        Assert.True(result.Ok);
        Assert.Null(result.Code);
        Assert.Equal(1, fixture.Friends.PendingCount);

        // 推送里带申请人昵称，且验证消息已去首尾空白。
        var notification = Assert.IsType<FriendReq>(outcome.Notification);
        Assert.Equal(fixture.Me.UserId, notification.FromUserId);
        Assert.Equal("我", notification.Nickname);
        Assert.Equal("我是隔壁班的", notification.Message);
    }

    [Fact]
    public async Task 添加自己_回1007且不落库()
    {
        var fixture = await Fixture.CreateAsync();

        AssertFailure(await fixture.AddAsync(toUserId: fixture.Me.UserId), ErrorCodes.InvalidInput);
        Assert.Equal(0, fixture.Friends.PendingCount);
    }

    [Fact]
    public async Task 空目标_回1007()
    {
        var fixture = await Fixture.CreateAsync();

        AssertFailure(await fixture.AddAsync(toUserId: "   "), ErrorCodes.InvalidInput);
        Assert.Equal(0, fixture.Friends.PendingCount);
    }

    [Fact]
    public async Task 验证消息超长_回1007且不落库()
    {
        var fixture = await Fixture.CreateAsync();

        AssertFailure(await fixture.AddAsync(note: new string('字', 101)), ErrorCodes.InvalidInput);
        Assert.Equal(0, fixture.Friends.PendingCount);
    }

    [Fact]
    public async Task 验证消息恰好100字符_允许()
    {
        var fixture = await Fixture.CreateAsync();

        var outcome = await fixture.AddAsync(note: new string('字', 100));

        Assert.True(Assert.IsType<FriendAddResult>(outcome.Response).Ok);
    }

    [Fact]
    public async Task 目标不存在_回1004()
    {
        var fixture = await Fixture.CreateAsync();

        AssertFailure(await fixture.AddAsync(toUserId: "000000000000000000000000"), ErrorCodes.UserNotFound);
        Assert.Equal(0, fixture.Friends.PendingCount);
    }

    /// <summary>目标 id 是攻击者可控的任意字符串：格式非法按「不存在」处理，不能抛异常。</summary>
    [Fact]
    public async Task 目标id格式非法_按不存在处理()
    {
        var fixture = await Fixture.CreateAsync();

        AssertFailure(await fixture.AddAsync(toUserId: "not-an-object-id"), ErrorCodes.UserNotFound);
    }

    [Fact]
    public async Task 已是好友_回1005()
    {
        var fixture = await Fixture.CreateAsync();
        fixture.Friends.AddFriend(fixture.Me.UserId, fixture.Target.UserId);

        var result = AssertFailure(await fixture.AddAsync(), ErrorCodes.AlreadyFriendOrPending);
        Assert.Contains("已经是好友", result.Message);
        Assert.Equal(0, fixture.Friends.PendingCount);
    }

    [Fact]
    public async Task 已申请过_回1005且不产生第二条()
    {
        var fixture = await Fixture.CreateAsync();

        Assert.True(Assert.IsType<FriendAddResult>((await fixture.AddAsync()).Response).Ok);
        AssertFailure(await fixture.AddAsync(), ErrorCodes.AlreadyFriendOrPending);

        Assert.Equal(1, fixture.Friends.PendingCount);
    }

    /// <summary>对方先申请了我：文案必须指向「新的朋友」，否则用户会以为自己的申请失败了。</summary>
    [Fact]
    public async Task 对方已申请我_回1005并提示去新的朋友()
    {
        var fixture = await Fixture.CreateAsync();
        fixture.Friends.AddPending(fixture.Target.UserId, fixture.Me.UserId);

        var result = AssertFailure(await fixture.AddAsync(), ErrorCodes.AlreadyFriendOrPending);
        Assert.Contains("新的朋友", result.Message);
        Assert.Equal(1, fixture.Friends.PendingCount);
    }

    /// <summary>并发双击：第二条被唯一索引拦下，仍然只有一条待处理记录。</summary>
    /// <remarks>
    /// 用 <c>Task.Run</c> 把每次申请丢到线程池，才是真的并发——
    /// 直接 <c>Select(_ =&gt; fixture.AddAsync())</c> 会因为 fake 全部同步完成而退化成串行，
    /// 那测的只是「第二次申请被关系查重挡住」，测不到唯一索引那条路径。
    /// </remarks>
    [Fact]
    public async Task 并发重复申请_只落一条()
    {
        var fixture = await Fixture.CreateAsync();

        var outcomes = await Task.WhenAll(
            Enumerable.Range(0, 8).Select(_ => Task.Run(() => fixture.AddAsync())));

        var succeeded = outcomes.Count(o => ((FriendAddResult)o.Response).Ok);
        var rejected = outcomes.Count(o => !((FriendAddResult)o.Response).Ok);

        Assert.Equal(1, succeeded);
        Assert.Equal(7, rejected);
        Assert.Equal(1, fixture.Friends.PendingCount);
    }
}
