using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 搜索处理单测：排除自己、四种关系标注、空/超长关键词不打库。
/// </summary>
/// <remarks>
/// 关系标注是这一卡的主要风险点：<c>friend</c> 与 <c>pending</c> 同时成立时界面该显示哪个，
/// 一旦优先级写反，用户会看到一个「已成好友却还显示等待验证」的按钮。
/// </remarks>
public sealed class FriendSearchHandlerTests
{
    private static async Task<UserRecord> AddUserAsync(
        FakeUserStore store,
        string username,
        string nickname = "测试昵称")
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

    private static Task<IMessage> SearchAsync(FakeUserStore users, FakeFriendStore friends, string keyword, string viewerId)
        => FriendSearchHandler.HandleAsync(users, friends, new FriendSearch(keyword), viewerId);

    [Fact]
    public async Task 空关键词_回空列表且不查关系()
    {
        var users = new FakeUserStore();
        await AddUserAsync(users, "alice_1");
        var friends = new FakeFriendStore();

        var result = Assert.IsType<FriendSearchResult>(await SearchAsync(users, friends, "   ", "viewer"));

        Assert.Empty(result.Items);
        // 空关键词若下推到存储层，`^` 会变成全表扫描。
        Assert.Equal(0, friends.RelationQueryCalls);
    }

    [Fact]
    public async Task 超长关键词_回空列表()
    {
        var users = new FakeUserStore();
        var friends = new FakeFriendStore();

        var result = Assert.IsType<FriendSearchResult>(
            await SearchAsync(users, friends, new string('a', 21), "viewer"));

        Assert.Empty(result.Items);
        Assert.Equal(0, friends.RelationQueryCalls);
    }

    [Fact]
    public async Task 结果排除自己()
    {
        var users = new FakeUserStore();
        var me = await AddUserAsync(users, "self_1", "我自己");
        await AddUserAsync(users, "self_2", "别人");
        var friends = new FakeFriendStore();

        var result = Assert.IsType<FriendSearchResult>(
            await SearchAsync(users, friends, "self", me.UserId));

        Assert.Single(result.Items);
        Assert.Equal("别人", result.Items[0].Nickname);
        Assert.DoesNotContain(result.Items, i => i.UserId == me.UserId);
    }

    [Fact]
    public async Task 四种关系标注正确()
    {
        var users = new FakeUserStore();
        var me = await AddUserAsync(users, "t2_me", "我");
        var isFriend = await AddUserAsync(users, "t2_friend", "好友");
        var pendingOut = await AddUserAsync(users, "t2_out", "我申请过");
        var pendingIn = await AddUserAsync(users, "t2_in", "申请过我");
        var stranger = await AddUserAsync(users, "t2_none", "陌生人");

        var friends = new FakeFriendStore();
        friends.AddFriend(me.UserId, isFriend.UserId);
        friends.AddPending(me.UserId, pendingOut.UserId);
        friends.AddPending(pendingIn.UserId, me.UserId);

        var result = Assert.IsType<FriendSearchResult>(await SearchAsync(users, friends, "t2_", me.UserId));

        var byId = result.Items.ToDictionary(i => i.UserId, i => i.Relation, StringComparer.Ordinal);
        Assert.Equal(Relation.Friend, byId[isFriend.UserId]);
        Assert.Equal(Relation.PendingOut, byId[pendingOut.UserId]);
        Assert.Equal(Relation.PendingIn, byId[pendingIn.UserId]);
        Assert.Equal(Relation.None, byId[stranger.UserId]);

        // 关系查询必须是一次批量，而不是每个候选一次——一屏 20 条就是 20 次往返。
        Assert.Equal(1, friends.RelationQueryCalls);
    }

    [Fact]
    public async Task 已是好友且有待处理申请_显示为好友()
    {
        var users = new FakeUserStore();
        var me = await AddUserAsync(users, "prio_me", "我");
        var target = await AddUserAsync(users, "prio_target", "目标");

        var friends = new FakeFriendStore();
        friends.AddFriend(me.UserId, target.UserId);
        friends.AddPending(target.UserId, me.UserId);

        var result = Assert.IsType<FriendSearchResult>(await SearchAsync(users, friends, "prio_", me.UserId));

        Assert.Equal(Relation.Friend, Assert.Single(result.Items).Relation);
    }

    [Fact]
    public async Task 无命中_回空列表()
    {
        var users = new FakeUserStore();
        var friends = new FakeFriendStore();

        var result = Assert.IsType<FriendSearchResult>(await SearchAsync(users, friends, "nobody", "viewer"));

        Assert.Empty(result.Items);
    }
}
