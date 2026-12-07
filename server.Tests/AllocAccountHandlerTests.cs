using Peerline.Server.Handlers;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 账号编号分配单测：格式、递增、跨年重置。
/// </summary>
/// <remarks>
/// 这组用例存在的理由：编号是登录名，也是「按编号加好友」的唯一寻址键。
/// 它一旦重复，唯一索引会让第二个人的注册莫名其妙失败；一旦跨年不重置，
/// 编号会变成一串看不出年份的流水号，而协议 §3.3 承诺了按年分段。
/// </remarks>
public sealed class AllocAccountHandlerTests
{
    private static readonly DateTime In2026 = new(2026, 12, 7, 8, 0, 0, DateTimeKind.Utc);

    [Fact]
    public async Task 首次分配_从当年0001开始()
    {
        var store = new FakeUserStore();

        var allocated = await AllocAccountHandler.HandleAsync(store, In2026);

        Assert.Equal("U-2026-0001", allocated.Username);
    }

    [Fact]
    public async Task 连续分配_序号递增且不重复()
    {
        var store = new FakeUserStore();

        var first = await AllocAccountHandler.HandleAsync(store, In2026);
        var second = await AllocAccountHandler.HandleAsync(store, In2026);
        var third = await AllocAccountHandler.HandleAsync(store, In2026);

        Assert.Equal("U-2026-0001", first.Username);
        Assert.Equal("U-2026-0002", second.Username);
        Assert.Equal("U-2026-0003", third.Username);
    }

    [Fact]
    public async Task 跨年_序号重置但年份跟随服务端时钟()
    {
        var store = new FakeUserStore();
        var nextYear = new DateTime(2027, 1, 1, 0, 0, 1, DateTimeKind.Utc);

        _ = await AllocAccountHandler.HandleAsync(store, In2026);
        var second2026 = await AllocAccountHandler.HandleAsync(store, In2026);
        var first2027 = await AllocAccountHandler.HandleAsync(store, nextYear);

        Assert.Equal("U-2026-0002", second2026.Username);
        Assert.Equal("U-2027-0001", first2027.Username);
    }

    [Fact]
    public async Task 序号超过9999_自然变五位()
    {
        var store = new FakeUserStore();
        // 直接把计数器推过四位数：真实场景要注册一万个账号，用例里只关心补零逻辑。
        for (var i = 0; i < 9999; i++)
        {
            _ = await store.NextUserSequenceAsync(2026);
        }

        var allocated = await AllocAccountHandler.HandleAsync(store, In2026);

        Assert.Equal("U-2026-10000", allocated.Username);
        Assert.True(AccountNumber.IsValid(allocated.Username));
    }

    [Fact]
    public void 格式校验_拒绝自选用户名与畸形编号()
    {
        Assert.True(AccountNumber.IsValid("U-2026-0001"));
        Assert.True(AccountNumber.IsValid("U-2026-10000"));

        Assert.False(AccountNumber.IsValid("bob"));
        Assert.False(AccountNumber.IsValid("U2026-0001"));
        Assert.False(AccountNumber.IsValid("U-26-0001"));
        Assert.False(AccountNumber.IsValid("U-2026-001"));
        Assert.False(AccountNumber.IsValid("u-2026-0001")); // 归一化前的原样形态不是合法落库值
    }

    [Fact]
    public void 归一化_只对编号形态转大写()
    {
        // 编号：小写抄错也要能登进去。
        Assert.Equal("U-2026-0001", AccountNumber.Normalize(" u-2026-0001 "));

        // 历史账号（编号体系上线前注册的）：不能被改成大写，否则查不到。
        Assert.Equal("demo_a", AccountNumber.Normalize("demo_a"));
    }
}
