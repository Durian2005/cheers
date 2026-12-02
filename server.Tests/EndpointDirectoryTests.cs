using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 端点目录：正向（userId → 端点）与反向（指纹 → userId）两张索引必须同增同删。
/// </summary>
/// <remarks>
/// 只更新正向索引的后果不是"功能少一点"，而是反查永远返回空 ——
/// 现象是"好友连不上"，且看不出是目录的问题。所以每条用例都同时盯 <see cref="EndpointDirectory.UserCount"/>
/// 与 <see cref="EndpointDirectory.FingerprintCount"/>，两张表一旦走岔立刻暴露。
/// </remarks>
public sealed class EndpointDirectoryTests
{
    private static EndpointEntry Entry(string ip = "192.168.1.5", ushort port = 51234, char fingerprint = 'a') =>
        new(ip, port, new string(fingerprint, 64));

    [Fact]
    public void 登记后_正反两个方向都能查到()
    {
        var directory = new EndpointDirectory();
        var entry = Entry();

        directory.Register("u1", entry);

        Assert.True(directory.TryGet("u1", out var stored));
        Assert.Equal(entry, stored);
        Assert.Equal("u1", directory.FindUserByFingerprint(entry.CertFingerprint));
        Assert.Equal(directory.UserCount, directory.FingerprintCount);
    }

    [Fact]
    public void 换指纹重登记_旧指纹不再可反查()
    {
        var directory = new EndpointDirectory();

        directory.Register("u1", Entry(fingerprint: 'a'));
        directory.Register("u1", Entry(port: 52000, fingerprint: 'b'));

        // 换证书重连：旧指纹必须失效，否则一张废弃证书还能反查到这个人。
        Assert.Null(directory.FindUserByFingerprint(new string('a', 64)));
        Assert.Equal("u1", directory.FindUserByFingerprint(new string('b', 64)));
        Assert.Equal(1, directory.UserCount);
        Assert.Equal(1, directory.FingerprintCount);
    }

    [Fact]
    public void 移除后_两个方向都查不到()
    {
        var directory = new EndpointDirectory();
        var entry = Entry();
        directory.Register("u1", entry);

        directory.Remove("u1");

        Assert.False(directory.TryGet("u1", out _));
        Assert.Null(directory.FindUserByFingerprint(entry.CertFingerprint));
        Assert.Equal(0, directory.UserCount);
        Assert.Equal(0, directory.FingerprintCount);
    }

    [Fact]
    public void 同一用户重复登记_条目数不增长()
    {
        var directory = new EndpointDirectory();

        directory.Register("u1", Entry(port: 50000));
        directory.Register("u1", Entry(port: 50001));
        directory.Register("u1", Entry(port: 50002));

        Assert.Equal(1, directory.UserCount);
        Assert.Equal(1, directory.FingerprintCount);
        Assert.True(directory.TryGet("u1", out var stored));
        Assert.Equal(50002, stored!.Port);
    }

    [Fact]
    public void 多个用户_互不覆盖()
    {
        var directory = new EndpointDirectory();

        directory.Register("u1", Entry(ip: "192.168.1.5", fingerprint: 'a'));
        directory.Register("u2", Entry(ip: "192.168.1.6", fingerprint: 'b'));

        Assert.True(directory.TryGet("u1", out var first));
        Assert.True(directory.TryGet("u2", out var second));
        Assert.Equal("192.168.1.5", first!.Ip);
        Assert.Equal("192.168.1.6", second!.Ip);
        Assert.Equal("u1", directory.FindUserByFingerprint(new string('a', 64)));
        Assert.Equal("u2", directory.FindUserByFingerprint(new string('b', 64)));
    }

    [Fact]
    public void 移除一个用户_不影响另一个()
    {
        var directory = new EndpointDirectory();
        directory.Register("u1", Entry(fingerprint: 'a'));
        directory.Register("u2", Entry(fingerprint: 'b'));

        directory.Remove("u1");

        Assert.False(directory.TryGet("u1", out _));
        Assert.True(directory.TryGet("u2", out _));
        Assert.Equal("u2", directory.FindUserByFingerprint(new string('b', 64)));
        Assert.Equal(directory.UserCount, directory.FingerprintCount);
    }

    [Fact]
    public void 移除不存在的用户_不抛异常也不影响计数()
    {
        var directory = new EndpointDirectory();
        directory.Register("u1", Entry());

        directory.Remove("u404");

        Assert.Equal(1, directory.UserCount);
        Assert.Equal(1, directory.FingerprintCount);
    }
}
