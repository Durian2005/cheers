using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 好友列表：资料补齐、在线标记由回调决定、不排序。
/// </summary>
/// <remarks>
/// 排序是展示规则（在线优先 + 昵称），刻意留在客户端：
/// 服务端一旦开始排序，改规则就得改协议。这里断言的是「不排序也不丢人」。
/// </remarks>
public sealed class FriendListHandlerTests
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
            Avatar = "a3",
            PasswordHash = "pbkdf2$10000$AAAA$BBBB",
            CreatedAt = DateTime.UtcNow,
        };

        await store.InsertAsync(user);
        return user;
    }

    [Fact]
    public async Task 没有好友_返回空列表()
    {
        var users = new FakeUserStore();
        var friends = new FakeFriendStore();
        var me = await AddUserAsync(users, "list_me", "我");

        var result = Assert.IsType<FriendList>(
            await FriendListHandler.HandleAsync(friends, users, me.UserId, _ => true));

        Assert.Empty(result.Items);
    }

    [Fact]
    public async Task 好友列表_补齐资料且带在线标记()
    {
        var users = new FakeUserStore();
        var friends = new FakeFriendStore();
        var me = await AddUserAsync(users, "fl_me", "我");
        var online = await AddUserAsync(users, "fl_online", "在线的", "在线签名");
        var offline = await AddUserAsync(users, "fl_offline", "离线的");

        friends.AddFriend(me.UserId, online.UserId);
        friends.AddFriend(me.UserId, offline.UserId);

        var result = Assert.IsType<FriendList>(
            await FriendListHandler.HandleAsync(
                friends,
                users,
                me.UserId,
                id => id == online.UserId));

        Assert.Equal(2, result.Items.Length);

        var onlineItem = Assert.Single(result.Items, i => i.UserId == online.UserId);
        Assert.Equal("在线的", onlineItem.Nickname);
        Assert.Equal("在线签名", onlineItem.Signature);
        Assert.True(onlineItem.Online);

        var offlineItem = Assert.Single(result.Items, i => i.UserId == offline.UserId);
        Assert.False(offlineItem.Online);
    }

    [Fact]
    public async Task 好友账号已不存在_从列表消失()
    {
        var users = new FakeUserStore();
        var friends = new FakeFriendStore();
        var me = await AddUserAsync(users, "gone_me", "我");
        var ghostId = MongoDB.Bson.ObjectId.GenerateNewId().ToString();

        friends.AddFriend(me.UserId, ghostId);

        var result = Assert.IsType<FriendList>(
            await FriendListHandler.HandleAsync(friends, users, me.UserId, _ => false));

        // 关系记录还在，但人查不到：宁可不显示，也不显示一个空昵称的占位。
        Assert.Empty(result.Items);
    }
}
