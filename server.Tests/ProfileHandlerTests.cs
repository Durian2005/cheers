using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 资料更新：校验、只写传入字段、推送对象、失败时不碰库。
/// </summary>
/// <remarks>
/// 最要紧的两条是「部分字段更新不能清空其它字段」与「校验失败一次库都不碰」：
/// 前者会让用户改个签名把昵称弄丢，后者说明垃圾输入连查询资格都没有（与 T1.2 的顺序一致）。
/// </remarks>
public sealed class ProfileHandlerTests
{
    private sealed class Fixture
    {
        public FakeUserStore Users { get; } = new();

        public FakeFriendStore Friends { get; } = new();

        public UserRecord Me { get; private set; } = null!;

        public UserRecord Friend { get; private set; } = null!;

        public static async Task<Fixture> CreateAsync()
        {
            var fixture = new Fixture();
            fixture.Me = await AddUserAsync(fixture.Users, "acc_me", "我", "我的签名", "a1");
            fixture.Friend = await AddUserAsync(fixture.Users, "acc_friend", "好友", "好友签名", "a2");
            fixture.Friends.AddFriend(fixture.Me.UserId, fixture.Friend.UserId);
            return fixture;
        }

        public Task<ProfileUpdateOutcome> UpdateAsync(ProfileUpdate update, string? viewerId = null)
            => ProfileHandler.HandleAsync(Users, Friends, update, viewerId ?? Me.UserId);
    }

    private static async Task<UserRecord> AddUserAsync(
        FakeUserStore store,
        string username,
        string nickname,
        string signature,
        string avatar)
    {
        var user = new UserRecord
        {
            Username = username,
            Nickname = nickname,
            Signature = signature,
            Avatar = avatar,
            PasswordHash = "pbkdf2$10000$AAAA$BBBB",
            CreatedAt = DateTime.UtcNow,
        };

        await store.InsertAsync(user);
        return user;
    }

    [Fact]
    public async Task 改昵称_返回完整资料并准备推送给好友()
    {
        var fixture = await Fixture.CreateAsync();

        var outcome = await fixture.UpdateAsync(new ProfileUpdate(Nickname: "新名字"));

        var response = Assert.IsType<ProfileUpdated>(outcome.Response);
        Assert.True(response.Ok);
        Assert.Null(response.Code);

        // 回传的是落库后的完整值，不是请求回显：头像与签名没改也要带上。
        Assert.NotNull(response.User);
        Assert.Equal("新名字", response.User!.Nickname);
        Assert.Equal("我的签名", response.User.Signature);
        Assert.Equal("a1", response.User.Avatar);

        Assert.NotNull(outcome.Notification);
        Assert.Equal(fixture.Me.UserId, outcome.Notification!.UserId);
        Assert.Equal("新名字", outcome.Notification.Nickname);

        // 推送对象是好友全量（是否在线由会话层按目录决定）。
        Assert.Equal(new[] { fixture.Friend.UserId }, outcome.FriendIds);
    }

    [Fact]
    public async Task 只改签名_昵称与头像保持不变()
    {
        var fixture = await Fixture.CreateAsync();

        _ = await fixture.UpdateAsync(new ProfileUpdate(Signature: "换了签名"));

        var stored = await fixture.Users.FindByUserIdAsync(fixture.Me.UserId);
        Assert.NotNull(stored);
        Assert.Equal("我", stored!.Nickname);
        Assert.Equal("a1", stored.Avatar);
        Assert.Equal("换了签名", stored.Signature);
    }

    [Fact]
    public async Task 昵称与签名首尾空白被裁掉()
    {
        var fixture = await Fixture.CreateAsync();

        var outcome = await fixture.UpdateAsync(new ProfileUpdate(Nickname: "  新名字  ", Signature: "  签名  "));

        Assert.True(Assert.IsType<ProfileUpdated>(outcome.Response).Ok);
        var stored = await fixture.Users.FindByUserIdAsync(fixture.Me.UserId);
        Assert.Equal("新名字", stored?.Nickname);
        Assert.Equal("签名", stored?.Signature);
    }

    [Fact]
    public async Task 签名允许清空()
    {
        var fixture = await Fixture.CreateAsync();

        var outcome = await fixture.UpdateAsync(new ProfileUpdate(Signature: ""));

        Assert.True(Assert.IsType<ProfileUpdated>(outcome.Response).Ok);
        var stored = await fixture.Users.FindByUserIdAsync(fixture.Me.UserId);
        Assert.Equal(string.Empty, stored?.Signature);
    }

    [Theory]
    [InlineData(null, null, null)] // 三项全缺省是客户端 bug，不是 no-op
    [InlineData("", null, null)]
    [InlineData("       ", null, null)]
    [InlineData("这名昵称长得超过了二十四个字符的上限所以必须被拒绝掉才行呀", null, null)]
    [InlineData(null, null, "a0")]
    [InlineData(null, null, "a13")]
    [InlineData(null, null, "f:123")]
    [InlineData(null, null, "A1")]
    public async Task 非法输入_回1007且一次库都不碰(string? nickname, string? signature, string? avatar)
    {
        var fixture = await Fixture.CreateAsync();

        var outcome = await fixture.UpdateAsync(new ProfileUpdate(nickname, signature, avatar));

        var response = Assert.IsType<ProfileUpdated>(outcome.Response);
        Assert.False(response.Ok);
        Assert.Equal(ErrorCodes.InvalidInput, response.Code);
        Assert.Null(response.User);
        Assert.Null(outcome.Notification);
        Assert.Empty(outcome.FriendIds);

        Assert.Equal(0, fixture.Users.UpdateProfileCalls);
    }

    [Fact]
    public async Task 签名超长_回1007且一次库都不碰()
    {
        var fixture = await Fixture.CreateAsync();

        // 61 个字符正好越界（上限 60）。用生成串而不是手写长句：
        // 手写时长句到底几个字要靠数，数错了用例就静默失去意义。
        var outcome = await fixture.UpdateAsync(new ProfileUpdate(Signature: new string('签', 61)));

        var response = Assert.IsType<ProfileUpdated>(outcome.Response);
        Assert.False(response.Ok);
        Assert.Equal(ErrorCodes.InvalidInput, response.Code);
        Assert.Equal(0, fixture.Users.UpdateProfileCalls);
    }

    [Theory]
    [InlineData("a1")]
    [InlineData("a9")]
    [InlineData("a12")]
    public async Task 合法头像编号通过(string avatar)
    {
        var fixture = await Fixture.CreateAsync();

        var outcome = await fixture.UpdateAsync(new ProfileUpdate(Avatar: avatar));

        Assert.True(Assert.IsType<ProfileUpdated>(outcome.Response).Ok);
        var stored = await fixture.Users.FindByUserIdAsync(fixture.Me.UserId);
        Assert.Equal(avatar, stored?.Avatar);
    }

    [Fact]
    public async Task 账号不存在_回1004且不推送()
    {
        var fixture = await Fixture.CreateAsync();

        var outcome = await fixture.UpdateAsync(
            new ProfileUpdate(Nickname: "新名字"),
            viewerId: "000000000000000000000000");

        var response = Assert.IsType<ProfileUpdated>(outcome.Response);
        Assert.False(response.Ok);
        Assert.Equal(ErrorCodes.UserNotFound, response.Code);
        Assert.Null(outcome.Notification);
        Assert.Empty(outcome.FriendIds);
    }

    [Fact]
    public async Task 没有好友时_推送列表为空但保存成功()
    {
        var fixture = await Fixture.CreateAsync();
        var lonely = await AddUserAsync(fixture.Users, "acc_lonely", "孤独的人", "", "a3");

        var outcome = await fixture.UpdateAsync(new ProfileUpdate(Nickname: "改名"), lonely.UserId);

        Assert.True(Assert.IsType<ProfileUpdated>(outcome.Response).Ok);
        Assert.NotNull(outcome.Notification);
        Assert.Empty(outcome.FriendIds);
    }
}
