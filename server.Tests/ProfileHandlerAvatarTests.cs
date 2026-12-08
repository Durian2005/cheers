using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 头像取值的校验边界：内置编号、自定义图片 data URI，以及必须被拒的形态。
/// </summary>
/// <remarks>
/// 这组用例的重点不是「合法值能存」，而是「什么必须挡住」：
/// SVG（可内嵌脚本）、超长字符串（会随列表帧放大）、以及伪装成 data URI 的任意文本。
/// 校验只写在前端是不够的——绕过界面直接发帧是可行的。
/// </remarks>
public sealed class ProfileHandlerAvatarTests
{
    private const string Password = "Test#12345";

    /// <summary>一张 1×1 JPEG 的 base64，仅用于构造形态合法的自定义头像。</summary>
    private const string JpegAvatar =
        "data:image/jpeg;base64,/9j/4AAQSkZJRgABAQEAYABgAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0a"
        + "HBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/wAALCAABAAEBAREA/8QAFAABAAAAAAAAAAAAAAAA"
        + "AAAACf/EABQQAQAAAAAAAAAAAAAAAAAAAAD/2gAIAQEAAD8AKp//2Q==";

    private const string PngAvatar = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    private const string WebpAvatar = "data:image/webp;base64,UklGRh4AAABXRUJQVlA4TBEAAAAvAAAAAAfQ//73v/+BiOh/AAA=";

    [Theory]
    [InlineData("a1")]
    [InlineData("a12")]
    [InlineData(JpegAvatar)]
    [InlineData(PngAvatar)]
    [InlineData(WebpAvatar)]
    public async Task 合法头像_保存成功(string avatar)
    {
        var (outcome, _) = await UpdateAvatarAsync(avatar);

        var updated = Assert.IsType<ProfileUpdated>(outcome.Response);
        Assert.True(updated.Ok);
        Assert.Equal(avatar, updated.User!.Avatar);
    }

    [Theory]
    [InlineData("a0")]
    [InlineData("a13")]
    [InlineData("")]
    [InlineData("   ")]
    [InlineData("avatar.png")]
    [InlineData("https://example.com/a.png")]
    public async Task 非内置非图片_被拒(string avatar)
    {
        var (outcome, _) = await UpdateAvatarAsync(avatar);

        var updated = Assert.IsType<ProfileUpdated>(outcome.Response);
        Assert.False(updated.Ok);
        Assert.Equal(ErrorCodes.InvalidInput.ToString(), updated.Code?.ToString());
    }

    /// <summary>
    /// SVG 必须被拒：它能内嵌 <c>&lt;script&gt;</c>，而客户端用 <c>&lt;img src&gt;</c> 渲染头像。
    /// 放行等于把「换头像」变成一条存储型 XSS 路径——这是本组用例里最重要的一条。
    /// </summary>
    [Theory]
    [InlineData("data:image/svg+xml;base64,PHN2Zz48c2NyaXB0PmFsZXJ0KDEpPC9zY3JpcHQ+PC9zdmc+")]
    [InlineData("data:image/svg+xml,<svg onload=alert(1)></svg>")]
    [InlineData("data:image/gif;base64,R0lGODlhAQABAAAAACw=")]
    public async Task 非白名单图片格式_被拒(string avatar)
    {
        var (outcome, _) = await UpdateAvatarAsync(avatar);

        var updated = Assert.IsType<ProfileUpdated>(outcome.Response);
        Assert.False(updated.Ok);
    }

    /// <summary>载荷不是 base64 字母表时拒绝：服务端不解码图片，但至少要长得像一张图。</summary>
    [Theory]
    [InlineData("data:image/jpeg;base64,")]
    [InlineData("data:image/jpeg;base64,!!!not-base64!!!")]
    [InlineData("data:image/jpeg;base64,abc def")]
    [InlineData("data:image/jpeg;base64,<script>")]
    public async Task 载荷非法_被拒(string avatar)
    {
        var (outcome, _) = await UpdateAvatarAsync(avatar);

        var updated = Assert.IsType<ProfileUpdated>(outcome.Response);
        Assert.False(updated.Ok);
    }

    /// <summary>超过 48 KB 上限直接拒：头像会随列表帧逐条下发，单条放大等于列表放大。</summary>
    [Fact]
    public async Task 超过长度上限_被拒()
    {
        var oversized = "data:image/jpeg;base64," + new string('A', 48 * 1024);

        var (outcome, store) = await UpdateAvatarAsync(oversized);

        var updated = Assert.IsType<ProfileUpdated>(outcome.Response);
        Assert.False(updated.Ok);

        // 被拒的值不能落库：否则"校验通过才存"这句话就只是注释。
        var record = await store.FindByUsernameAsync(TestAccounts.Number("ava_oversize"));
        Assert.Null(record!.Avatar);
    }

    /// <summary>边界值：恰好 48 KB 以内应当通过（上限是「不超过」）。</summary>
    [Fact]
    public async Task 恰好在上限内_通过()
    {
        const string prefix = "data:image/jpeg;base64,";
        var payload = new string('A', 48 * 1024 - prefix.Length);

        var (outcome, _) = await UpdateAvatarAsync(prefix + payload);

        var updated = Assert.IsType<ProfileUpdated>(outcome.Response);
        Assert.True(updated.Ok);
    }

    private static async Task<(ProfileUpdateOutcome Outcome, FakeUserStore Store)> UpdateAvatarAsync(string avatar)
    {
        var store = new FakeUserStore();
        var username = avatar.Length > 100 ? TestAccounts.Number("ava_oversize") : TestAccounts.Number("ava_user");

        var stage1 = PasswordHasherTests.DeriveStage1(username, Password);
        var registered = await RegisterHandler.HandleAsync(store, new Register(username, stage1, "头像测试"));
        Assert.True(registered.Ok);

        var record = await store.FindByUsernameAsync(username);
        Assert.NotNull(record);

        var outcome = await ProfileHandler.HandleAsync(
            store,
            new FakeFriendStore(),
            new ProfileUpdate(Avatar: avatar),
            record!.UserId!);

        return (outcome, store);
    }
}
