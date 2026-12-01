using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 同意好友申请：建立双向关系、两条不同的 FRIEND_ADDED、重复处理拦截。
/// </summary>
/// <remarks>
/// 最要紧的一条是「没有申请也能同意」：如果 <c>AcceptRequestAsync</c> 不先确认申请存在，
/// 任何登录用户都能直接发 <c>FRIEND_ACCEPT</c> 给自己凭空造出一个好友——
/// 那是越权写入，比任何界面 bug 都严重。
/// </remarks>
public sealed class FriendAcceptHandlerTests
{
    private sealed class Fixture
    {
        public FakeUserStore Users { get; } = new();

        public FakeFriendStore Friends { get; } = new();

        public UserRecord Applicant { get; private set; } = null!;

        public UserRecord Me { get; private set; } = null!;

        public static async Task<Fixture> CreateAsync(bool withPending = true)
        {
            var fixture = new Fixture();
            fixture.Applicant = await AddUserAsync(fixture.Users, "acc_applicant", "申请人", "申请人签名");
            fixture.Me = await AddUserAsync(fixture.Users, "acc_me", "我", "我的签名");

            if (withPending)
            {
                fixture.Friends.AddPending(fixture.Applicant.UserId, fixture.Me.UserId, "求通过");
            }

            return fixture;
        }

        public Task<FriendAcceptOutcome> AcceptAsync(
            Func<string, bool>? isOnline = null,
            string? fromUserId = null)
            => FriendAcceptHandler.HandleAsync(
                Users,
                Friends,
                new FriendAccept(fromUserId ?? Applicant.UserId),
                Me.UserId,
                isOnline ?? (_ => false));
    }

    private static async Task<UserRecord> AddUserAsync(
        FakeUserStore store,
        string username,
        string nickname,
        string signature)
    {
        var user = new UserRecord
        {
            Username = username,
            Nickname = nickname,
            Signature = signature,
            Avatar = "a2",
            PasswordHash = "pbkdf2$10000$AAAA$BBBB",
            CreatedAt = DateTime.UtcNow,
        };

        await store.InsertAsync(user);
        return user;
    }

    [Fact]
    public async Task 同意成功_建立双向关系并返回两条不同通知()
    {
        var fixture = await Fixture.CreateAsync();

        var outcome = await fixture.AcceptAsync();

        Assert.True(Assert.IsType<FriendAcceptResult>(outcome.Response).Ok);
        Assert.Equal(FriendRequestStatus.Accepted, fixture.Friends.FindRequest(fixture.Applicant.UserId, fixture.Me.UserId)!.Status);

        // 两条通知内容必须不同：自己那条是「我加到了申请人」，推给对方那条是「申请人加到了我」。
        var self = Assert.IsType<FriendAdded>(outcome.SelfNotification);
        Assert.Equal(fixture.Applicant.UserId, self.Friend.UserId);
        Assert.Equal("申请人", self.Friend.Nickname);

        Assert.Equal(fixture.Applicant.UserId, outcome.PeerUserId);
        var peer = Assert.IsType<FriendAdded>(outcome.PeerNotification);
        Assert.Equal(fixture.Me.UserId, peer.Friend.UserId);
        Assert.Equal("我", peer.Friend.Nickname);
    }

    /// <summary>没有申请就直接同意：必须拒绝，且**不能**顺手把关系写进去。</summary>
    [Fact]
    public async Task 无对应申请_回1005且不建立关系()
    {
        var fixture = await Fixture.CreateAsync(withPending: false);

        var outcome = await fixture.AcceptAsync();

        var result = Assert.IsType<FriendAcceptResult>(outcome.Response);
        Assert.False(result.Ok);
        Assert.Equal(ErrorCodes.AlreadyFriendOrPending, result.Code);
        Assert.Null(outcome.SelfNotification);
        Assert.Null(outcome.PeerNotification);

        // 关键断言：关系表里什么都没发生。
        var relations = await fixture.Friends.GetRelationsAsync(
            fixture.Me.UserId,
            [fixture.Applicant.UserId]);
        Assert.Equal(Relation.None, relations[fixture.Applicant.UserId]);
    }

    [Fact]
    public async Task 重复同意_第二次回1005()
    {
        var fixture = await Fixture.CreateAsync();

        Assert.True(Assert.IsType<FriendAcceptResult>((await fixture.AcceptAsync()).Response).Ok);

        var second = Assert.IsType<FriendAcceptResult>((await fixture.AcceptAsync()).Response);
        Assert.False(second.Ok);
        Assert.Equal(ErrorCodes.AlreadyFriendOrPending, second.Code);
        Assert.Contains("已处理", second.Message);
    }

    [Fact]
    public async Task 空申请人_回1007()
    {
        var fixture = await Fixture.CreateAsync();

        var result = Assert.IsType<FriendAcceptResult>((await fixture.AcceptAsync(fromUserId: "  ")).Response);

        Assert.False(result.Ok);
        Assert.Equal(ErrorCodes.InvalidInput, result.Code);
    }

    /// <summary>在线标记由调用方注入：处理器自己不知道谁在线，也不该去查。</summary>
    [Fact]
    public async Task 在线标记来自回调()
    {
        var fixture = await Fixture.CreateAsync();

        // 只有申请人在线。
        var outcome = await fixture.AcceptAsync(id => id == fixture.Applicant.UserId);

        Assert.True(outcome.SelfNotification!.Friend.Online);
        Assert.False(outcome.PeerNotification!.Friend.Online);
    }

    [Fact]
    public async Task 同意后进行拒绝_回1005()
    {
        var fixture = await Fixture.CreateAsync();
        await fixture.AcceptAsync();

        var reject = await FriendRejectHandler.HandleAsync(
            fixture.Friends,
            new FriendReject(fixture.Applicant.UserId),
            fixture.Me.UserId);

        var result = Assert.IsType<FriendRejectResult>(reject);
        Assert.False(result.Ok);
        Assert.Equal(ErrorCodes.AlreadyFriendOrPending, result.Code);
    }
}
