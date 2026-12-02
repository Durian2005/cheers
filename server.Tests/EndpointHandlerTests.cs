using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 端点上报：三条取值口径（源 IP、指纹规范化、端口 0）各自钉一条用例。
/// </summary>
/// <remarks>
/// 这几条都属于"错了也不报错、只是后来连不上"的类型，所以必须有单测把它们按住。
/// </remarks>
public sealed class EndpointHandlerTests
{
    private static string Fingerprint(char c = 'a') => new(c, 64);

    private static Endpoint Message(
        ushort port = 51234,
        string? fingerprint = null,
        string? lanIp = "10.0.0.7") =>
        new(port, fingerprint ?? Fingerprint(), lanIp);

    [Fact]
    public void 正常上报_IP取服务端观察到的源地址()
    {
        var directory = new EndpointDirectory();

        var ok = EndpointHandler.Handle(directory, Message(), "u1", "192.168.1.9:50000");

        Assert.True(ok);
        Assert.True(directory.TryGet("u1", out var entry));
        // 客户端自报 10.0.0.7，服务端看到的是 192.168.1.9 —— 以看到的为准。
        Assert.Equal("192.168.1.9", entry!.Ip);
        Assert.Equal(51234, entry.Port);
        Assert.Equal(Fingerprint(), entry.CertFingerprint);
    }

    [Fact]
    public void 大写指纹_规范成小写()
    {
        var directory = new EndpointDirectory();

        var ok = EndpointHandler.Handle(directory, Message(fingerprint: Fingerprint('A')), "u1", "192.168.1.9:50000");

        Assert.True(ok);
        // 协议 §7.1 要求全项目统一小写；客户端发大写时若原样存下，发起方算出的指纹永远对不上。
        Assert.Equal("u1", directory.FindUserByFingerprint(Fingerprint('a')));
        Assert.Null(directory.FindUserByFingerprint(Fingerprint('A')));
    }

    [Fact]
    public void 端口为零_拒绝登记()
    {
        var directory = new EndpointDirectory();

        var ok = EndpointHandler.Handle(directory, Message(port: 0), "u1", "192.168.1.9:50000");

        Assert.False(ok);
        Assert.Equal(0, directory.UserCount);
    }

    [Theory]
    [InlineData("")]
    [InlineData("abc")]                                              // 太短
    [InlineData("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz")] // 非十六进制
    [InlineData("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")]  // 63 位
    public void 指纹非法_拒绝登记(string fingerprint)
    {
        var directory = new EndpointDirectory();

        var ok = EndpointHandler.Handle(directory, Message(fingerprint: fingerprint), "u1", "192.168.1.9:50000");

        Assert.False(ok);
        Assert.Equal(0, directory.UserCount);
    }

    [Fact]
    public void 源地址解析不出来_退回自报IP()
    {
        var directory = new EndpointDirectory();

        // 正常 TCP 连接不会走到这条分支；这里模拟"拿不到源地址"的异常情形。
        var ok = EndpointHandler.Handle(directory, Message(lanIp: "10.0.0.7"), "u1", "unknown");

        Assert.True(ok);
        Assert.True(directory.TryGet("u1", out var entry));
        Assert.Equal("10.0.0.7", entry!.Ip);
    }

    [Fact]
    public void 源地址与自报都不可用_拒绝()
    {
        var directory = new EndpointDirectory();

        var ok = EndpointHandler.Handle(directory, Message(lanIp: "不是IP"), "u1", "unknown");

        Assert.False(ok);
        Assert.Equal(0, directory.UserCount);
    }

    [Fact]
    public void 重复上报_覆盖旧端点不新增条目()
    {
        var directory = new EndpointDirectory();

        EndpointHandler.Handle(directory, Message(port: 50000), "u1", "192.168.1.9:1");
        EndpointHandler.Handle(directory, Message(port: 50001), "u1", "192.168.1.9:2");

        Assert.Equal(1, directory.UserCount);
        Assert.Equal(1, directory.FingerprintCount);
        Assert.True(directory.TryGet("u1", out var entry));
        Assert.Equal(50001, entry!.Port);
    }
}
