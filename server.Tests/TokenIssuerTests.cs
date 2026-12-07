using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// token 签发与失效判定：过期、单用户单 token、容量上限三条通道，以及显式撤销。
/// </summary>
/// <remarks>
/// 时间用注入时钟推进，不靠 <c>Thread.Sleep</c> 等 24 小时。
/// 这几条是 M1 遗留审计项的验收点（TokenIssuer 原本只签发、不判定、不过期）。
/// </remarks>
public sealed class TokenIssuerTests
{
    private static DateTimeOffset FixedNow => new(2026, 1, 1, 0, 0, 0, TimeSpan.Zero);

    [Fact]
    public void 签发后可按token查归属()
    {
        var issuer = new TokenIssuer();

        var token = issuer.Issue("u1");

        Assert.True(issuer.Validate(token));
        Assert.True(issuer.TryGetUserId(token, out var owner));
        Assert.Equal("u1", owner);
    }

    [Fact]
    public void token格式为64位小写十六进制()
    {
        var issuer = new TokenIssuer();

        var token = issuer.Issue("u1");

        // 32 字节随机数 → 64 个十六进制字符；小写与 userId 的口径一致。
        Assert.Matches("^[0-9a-f]{64}$", token);
    }

    [Fact]
    public void 同一用户二次签发_旧token立即失效()
    {
        var issuer = new TokenIssuer();

        var first = issuer.Issue("u1");
        var second = issuer.Issue("u1");

        Assert.NotEqual(first, second);
        Assert.False(issuer.Validate(first));
        Assert.True(issuer.Validate(second));
        // 单用户单 token：不能因为重新登录就在表里堆两条。
        Assert.Equal(1, issuer.Count);
    }

    [Fact]
    public void 到达有效期即失效()
    {
        var now = FixedNow;
        var issuer = new TokenIssuer(TimeSpan.FromHours(1), 10, () => now);
        var token = issuer.Issue("u1");

        now = now.AddMinutes(59);
        Assert.True(issuer.Validate(token));

        // 边界取「到期时刻不再有效」：ExpiresAt 与当前时间相等就算过期。
        now = FixedNow.AddHours(1);
        Assert.False(issuer.Validate(token));
    }

    [Fact]
    public void 过期后顺带回收_不留残条目()
    {
        var now = FixedNow;
        var issuer = new TokenIssuer(TimeSpan.FromMinutes(1), 10, () => now);
        var token = issuer.Issue("u1");

        now = now.AddMinutes(2);
        Assert.False(issuer.Validate(token));
        Assert.Equal(0, issuer.Count);
    }

    [Fact]
    public void 撤销后失效()
    {
        var issuer = new TokenIssuer();
        var token = issuer.Issue("u1");

        issuer.Revoke(token);

        Assert.False(issuer.Validate(token));
        Assert.Equal(0, issuer.Count);
    }

    [Fact]
    public void 按用户撤销_只影响该用户()
    {
        var issuer = new TokenIssuer();
        var first = issuer.Issue("u1");
        var second = issuer.Issue("u2");

        var revoked = issuer.RevokeUser("u1");

        Assert.Equal(first, revoked);
        Assert.False(issuer.Validate(first));
        // 另一个账号的凭据不该被连带清掉：改密码只关乎自己。
        Assert.True(issuer.Validate(second));
        Assert.Equal(1, issuer.Count);
    }

    [Fact]
    public void 按用户撤销_没有有效token时返回null()
    {
        var issuer = new TokenIssuer();
        Assert.Null(issuer.RevokeUser("u1"));
    }

    [Fact]
    public void 超出容量_淘汰最早签发()
    {
        var issuer = new TokenIssuer(TimeSpan.FromHours(1), 3);

        var t1 = issuer.Issue("u1");
        var t2 = issuer.Issue("u2");
        var t3 = issuer.Issue("u3");
        Assert.Equal(3, issuer.Count);

        var t4 = issuer.Issue("u4");

        // 上限是硬约束：只签发不回收就是内存泄漏。
        Assert.Equal(3, issuer.Count);
        Assert.False(issuer.Validate(t1));   // 最早的最先出局
        Assert.True(issuer.Validate(t2));
        Assert.True(issuer.Validate(t3));
        Assert.True(issuer.Validate(t4));
    }

    [Fact]
    public void 非法构造参数被拒()
    {
        Assert.Throws<ArgumentOutOfRangeException>(() => new TokenIssuer(TimeSpan.Zero, 10));
        Assert.Throws<ArgumentOutOfRangeException>(() => new TokenIssuer(TimeSpan.FromHours(1), 0));
    }

    [Fact]
    public void 空用户名不被接受()
    {
        var issuer = new TokenIssuer();

        Assert.Throws<ArgumentException>(() => issuer.Issue(string.Empty));
    }
}
