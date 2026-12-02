using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 反查限流器：滑动窗口，到点自动恢复。
/// </summary>
/// <remarks>
/// 用注入的假时钟而不是真的等一分钟——真等的话这条用例会拖慢整个测试套件，
/// 而且没人会跑第二次。
/// </remarks>
public sealed class IdentifyRateLimiterTests
{
    [Fact]
    public void 窗口内达到上限后拒绝()
    {
        var now = DateTimeOffset.UnixEpoch;
        var limiter = new IdentifyRateLimiter(limit: 3, window: TimeSpan.FromMinutes(1), clock: () => now);

        Assert.True(limiter.TryAcquire());
        Assert.True(limiter.TryAcquire());
        Assert.True(limiter.TryAcquire());
        Assert.False(limiter.TryAcquire());
    }

    [Fact]
    public void 窗口滑过后自动恢复()
    {
        var now = DateTimeOffset.UnixEpoch;
        var limiter = new IdentifyRateLimiter(limit: 2, window: TimeSpan.FromMinutes(1), clock: () => now);

        Assert.True(limiter.TryAcquire());
        Assert.True(limiter.TryAcquire());
        Assert.False(limiter.TryAcquire());

        // 恰好走过窗口：两条旧记录都过期。
        now = now.Add(TimeSpan.FromMinutes(1)).AddSeconds(1);
        Assert.True(limiter.TryAcquire());
        Assert.True(limiter.TryAcquire());
    }

    [Fact]
    public void 只释放过期的那些而不是清空()
    {
        var now = DateTimeOffset.UnixEpoch;
        var limiter = new IdentifyRateLimiter(limit: 2, window: TimeSpan.FromMinutes(1), clock: () => now);

        Assert.True(limiter.TryAcquire());          // t=0
        now = now.AddSeconds(30);
        Assert.True(limiter.TryAcquire());          // t=30
        Assert.False(limiter.TryAcquire());

        // t=61：t=0 那条过期，t=30 那条还在 —— 只能再放行 1 次。
        // 若实现成"到点清空整个窗口"，这里会错误地放行 2 次。
        now = new DateTimeOffset(1970, 1, 1, 0, 1, 1, TimeSpan.Zero);
        Assert.True(limiter.TryAcquire());
        Assert.False(limiter.TryAcquire());
    }

    [Fact]
    public void 被拒绝的请求不占配额()
    {
        var now = DateTimeOffset.UnixEpoch;
        var limiter = new IdentifyRateLimiter(limit: 1, window: TimeSpan.FromMinutes(1), clock: () => now);

        Assert.True(limiter.TryAcquire());
        Assert.False(limiter.TryAcquire());
        Assert.False(limiter.TryAcquire());

        // 若拒绝也入队，窗口会一直满着，正常用户永远等不到恢复。
        now = now.AddMinutes(2);
        Assert.True(limiter.TryAcquire());
    }
}
