using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 拒绝好友申请：只改状态、不建立关系、不通知申请方。
/// </summary>
/// <remarks>
/// 「不通知」这一条无法在处理器单测里直接断言（处理器本来就不发帧），
/// 端到端在 <c>FriendFlowTests</c> 里验：被拒方在收到 PING 的 PONG 之前不应收到任何别的帧。
/// </remarks>
public sealed class FriendRejectHandlerTests
{
    private static async Task<(FakeUserStore Users, FakeFriendStore Friends, UserRecord Me, UserRecord Other)> CreateAsync()
    {
        var users = new FakeUserStore();
        var friends = new FakeFriendStore();

        var me = await AddUserAsync(users, "rej_me", "我");
        var other = await AddUserAsync(users, "rej_other", "申请人");

        friends.AddPending(other.UserId, me.UserId, "求通过");
        return (users, friends, me, other);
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

    [Fact]
    public async Task 拒绝成功_状态变更但不建立关系()
    {
        var (_, friends, me, other) = await CreateAsync();

        var result = Assert.IsType<FriendRejectResult>(
            await FriendRejectHandler.HandleAsync(friends, new FriendReject(other.UserId), me.UserId));

        Assert.True(result.Ok);
        Assert.Equal(FriendRequestStatus.Rejected, friends.FindRequest(other.UserId, me.UserId)!.Status);

        // 拒绝不应该产生好友关系。
        var relations = await friends.GetRelationsAsync(me.UserId, [other.UserId]);
        Assert.Equal(Relation.None, relations[other.UserId]);
    }

    [Fact]
    public async Task 重复拒绝_第二次回1005()
    {
        var (_, friends, me, other) = await CreateAsync();

        Assert.True(Assert.IsType<FriendRejectResult>(
            await FriendRejectHandler.HandleAsync(friends, new FriendReject(other.UserId), me.UserId)).Ok);

        var second = Assert.IsType<FriendRejectResult>(
            await FriendRejectHandler.HandleAsync(friends, new FriendReject(other.UserId), me.UserId));

        Assert.False(second.Ok);
        Assert.Equal(ErrorCodes.AlreadyFriendOrPending, second.Code);
    }

    [Fact]
    public async Task 空申请人_回1007()
    {
        var (_, friends, me, _) = await CreateAsync();

        var result = Assert.IsType<FriendRejectResult>(
            await FriendRejectHandler.HandleAsync(friends, new FriendReject("  "), me.UserId));

        Assert.False(result.Ok);
        Assert.Equal(ErrorCodes.InvalidInput, result.Code);
    }

    /// <summary>拒绝一条根本不存在的申请：回 1005，且不产生任何记录。</summary>
    [Fact]
    public async Task 不存在的申请_回1005()
    {
        var (_, friends, me, _) = await CreateAsync();
        var stranger = MongoDB.Bson.ObjectId.GenerateNewId().ToString();

        var result = Assert.IsType<FriendRejectResult>(
            await FriendRejectHandler.HandleAsync(friends, new FriendReject(stranger), me.UserId));

        Assert.False(result.Ok);
        Assert.Equal(ErrorCodes.AlreadyFriendOrPending, result.Code);
        Assert.Equal(1, friends.RequestCount);   // 只有原本那一条
    }

    /// <summary>被拒之后再申请：应当允许（历史记录不阻塞新申请）。</summary>
    [Fact]
    public async Task 被拒后可以重新申请()
    {
        var (users, friends, me, other) = await CreateAsync();
        await FriendRejectHandler.HandleAsync(friends, new FriendReject(other.UserId), me.UserId);

        var add = await FriendAddHandler.HandleAsync(
            users,
            friends,
            new FriendAdd(me.UserId, "再试一次"),
            other.UserId);

        Assert.True(Assert.IsType<FriendAddResult>(add.Response).Ok);
        Assert.Equal(2, friends.RequestCount);   // 旧 rejected 还在，新 pending 另外一条
        Assert.Equal(1, friends.PendingCount);
    }
}
