using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 待处理申请列表：资料补齐、时间换算、只含待我处理的。
/// </summary>
/// <remarks>
/// 这条链路的实际风险不在逻辑而在时间：<c>createdAt</c> 存的是 UTC，
/// 若转 Unix 秒时不 SpecifyKind，在东八区会整体偏 8 小时，界面显示「昨天」。
/// </remarks>
public sealed class FriendPendingHandlerTests
{
    private static async Task<UserRecord> AddUserAsync(
        FakeUserStore store,
        string username,
        string nickname,
        string? signature = null)
    {
        var user = new UserRecord
        {
            Username = username,
            Nickname = nickname,
            Signature = signature,
            Avatar = "a1",
            PasswordHash = "pbkdf2$10000$AAAA$BBBB",
            CreatedAt = DateTime.UtcNow,
        };

        await store.InsertAsync(user);
        return user;
    }

    [Fact]
    public async Task 没有待处理申请_返回空列表()
    {
        var users = new FakeUserStore();
        var friends = new FakeFriendStore();
        var me = await AddUserAsync(users, "pending_me", "我");

        var result = Assert.IsType<FriendPending>(
            await FriendPendingHandler.HandleAsync(friends, users, me.UserId));

        Assert.Empty(result.Items);
    }

    [Fact]
    public async Task 待处理申请_补齐申请人资料()
    {
        var users = new FakeUserStore();
        var friends = new FakeFriendStore();
        var me = await AddUserAsync(users, "pend_me", "我");
        var applicant = await AddUserAsync(users, "pend_applicant", "申请人", "这是签名");

        friends.AddPending(applicant.UserId, me.UserId, "加个好友");

        var result = Assert.IsType<FriendPending>(
            await FriendPendingHandler.HandleAsync(friends, users, me.UserId));

        var item = Assert.Single(result.Items);
        Assert.Equal(applicant.UserId, item.FromUserId);
        Assert.Equal("申请人", item.Nickname);
        Assert.Equal("a1", item.Avatar);
        Assert.Equal("这是签名", item.Signature);
        Assert.Equal("加个好友", item.Message);

        // 时间必须是「刚才」，不是 8 小时前或 8 小时后。
        var now = DateTimeOffset.UtcNow.ToUnixTimeSeconds();
        Assert.InRange(item.Ts, now - 60, now + 60);
    }

    /// <summary>我发出的申请不该出现在「待我处理」里——那是对方的列表该显示的东西。</summary>
    [Fact]
    public async Task 只含待我处理的_不含我发出的()
    {
        var users = new FakeUserStore();
        var friends = new FakeFriendStore();
        var me = await AddUserAsync(users, "dir_me", "我");
        var other = await AddUserAsync(users, "dir_other", "对方");

        friends.AddPending(other.UserId, me.UserId, "收到的");
        friends.AddPending(me.UserId, other.UserId, "我发出的");

        var result = Assert.IsType<FriendPending>(
            await FriendPendingHandler.HandleAsync(friends, users, me.UserId));

        var item = Assert.Single(result.Items);
        Assert.Equal("收到的", item.Message);
    }

    /// <summary>申请人账号没了（理论上不该发生）：给空昵称，不能让整条列表 500。</summary>
    [Fact]
    public async Task 申请人资料缺失_退化为空昵称()
    {
        var users = new FakeUserStore();
        var friends = new FakeFriendStore();
        var me = await AddUserAsync(users, "ghost_me", "我");

        var ghostId = MongoDB.Bson.ObjectId.GenerateNewId().ToString();
        friends.AddPending(ghostId, me.UserId, "幽灵申请");

        var result = Assert.IsType<FriendPending>(
            await FriendPendingHandler.HandleAsync(friends, users, me.UserId));

        var item = Assert.Single(result.Items);
        Assert.Equal(ghostId, item.FromUserId);
        Assert.Equal(string.Empty, item.Nickname);
    }
}
