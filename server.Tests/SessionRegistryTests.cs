using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 在线会话目录：登记、顶号、注销判等。
/// </summary>
/// <remarks>
/// <see cref="SessionRegistry.Unregister"/> 的「只移除自己」是全类最容易写错的地方：
/// 账号被新连接顶掉后，旧会话要过一会儿才退出，无条件移除会把正在服务的新会话删掉，
/// 表现为「刚登录就显示离线」。这里逐条把两个方向都钉住。
/// </remarks>
public sealed class SessionRegistryTests
{
    /// <summary>构造一个不跑网络、只用于登记判等的会话对象。</summary>
    private static Session NewSession() => new(Stream.Null, "test", new FakeUserStore(), new TokenIssuer(), new FakeFriendStore());

    [Fact]
    public void 首次登记返回空_再次登记返回被顶掉的旧会话()
    {
        var registry = new SessionRegistry();
        var first = NewSession();
        var second = NewSession();

        Assert.Null(registry.Register("u1", first));
        var evicted = registry.Register("u1", second);

        Assert.Same(first, evicted);
        Assert.Same(second, registry.Find("u1"));
    }

    [Fact]
    public void 注销只移除自己_被顶掉的旧会话退出不影响新会话()
    {
        var registry = new SessionRegistry();
        var first = NewSession();
        var second = NewSession();

        registry.Register("u1", first);
        registry.Register("u1", second);

        // 旧会话此刻才跑完 finally，此时目录里登记的已经是 second。
        registry.Unregister("u1", first);

        Assert.True(registry.IsOnline("u1"));
        Assert.Same(second, registry.Find("u1"));
    }

    [Fact]
    public void 注销当前会话_目录中该用户消失()
    {
        var registry = new SessionRegistry();
        var session = NewSession();
        registry.Register("u1", session);

        registry.Unregister("u1", session);

        Assert.False(registry.IsOnline("u1"));
        Assert.Null(registry.Find("u1"));
        Assert.Empty(registry.OnlineUserIds);
    }

    [Fact]
    public void 不同账号互不影响()
    {
        var registry = new SessionRegistry();
        var a = NewSession();
        var b = NewSession();

        registry.Register("u1", a);
        registry.Register("u2", b);
        registry.Unregister("u1", a);

        Assert.False(registry.IsOnline("u1"));
        Assert.True(registry.IsOnline("u2"));
        Assert.Single(registry.OnlineUserIds);
    }
}
