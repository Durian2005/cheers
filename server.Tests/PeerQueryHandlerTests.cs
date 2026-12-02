using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 端点查询：只给好友返回端点，非好友一律"不在线"。
/// </summary>
/// <remarks>
/// 这是把好友引到某个地址的唯一入口，越权在这里的后果不是"看到不该看的数据"，
/// 而是"被引到别人的机器上"——所以要同时断言 <c>online</c> 与三个端点字段都没漏。
/// </remarks>
public sealed class PeerQueryHandlerTests
{
    private static EndpointEntry Entry(string ip = "192.168.1.5", ushort port = 51234) =>
        new(ip, port, new string('a', 64));

    [Fact]
    public async Task 好友且已上报端点_返回完整端点()
    {
        var friends = new FakeFriendStore();
        var directory = new EndpointDirectory();
        friends.AddFriend("me", "peer");
        directory.Register("peer", Entry());

        var result = await PeerQueryHandler.HandleAsync(friends, directory, new PeerQuery("peer"), "me");

        Assert.True(result.Online);
        Assert.Equal("peer", result.UserId);
        Assert.Equal("192.168.1.5", result.Ip);
        Assert.Equal(51234, result.Port);
        Assert.Equal(new string('a', 64), result.CertFingerprint);
    }

    [Fact]
    public async Task 好友但没上报端点_不在线且不带端点字段()
    {
        var friends = new FakeFriendStore();
        var directory = new EndpointDirectory();
        friends.AddFriend("me", "peer");

        var result = await PeerQueryHandler.HandleAsync(friends, directory, new PeerQuery("peer"), "me");

        Assert.False(result.Online);
        Assert.Equal(string.Empty, result.Ip);
        Assert.Equal(0, result.Port);
        Assert.Null(result.CertFingerprint);
    }

    [Fact]
    public async Task 非好友_即使端点存在也查不到()
    {
        var friends = new FakeFriendStore();
        var directory = new EndpointDirectory();
        directory.Register("stranger", Entry());

        var result = await PeerQueryHandler.HandleAsync(friends, directory, new PeerQuery("stranger"), "me");

        // 守的是端点信息，不是"这个人是否存在"。
        Assert.False(result.Online);
        Assert.Equal(string.Empty, result.Ip);
        Assert.Null(result.CertFingerprint);
    }

    [Fact]
    public async Task 待处理申请的人_不算好友_查不到端点()
    {
        var friends = new FakeFriendStore();
        var directory = new EndpointDirectory();
        directory.Register("pending", Entry());

        // 只有申请、没有建立关系：仍然是"非好友"。
        friends.AddPending("pending", "me", "加个好友");

        var result = await PeerQueryHandler.HandleAsync(friends, directory, new PeerQuery("pending"), "me");

        Assert.False(result.Online);
    }

    [Fact]
    public async Task 好友之间互查_各自拿到对方端点()
    {
        var friends = new FakeFriendStore();
        var directory = new EndpointDirectory();
        friends.AddFriend("a", "b");
        directory.Register("a", Entry(ip: "192.168.1.1", port: 50001));
        directory.Register("b", Entry(ip: "192.168.1.2", port: 50002));

        var fromA = await PeerQueryHandler.HandleAsync(friends, directory, new PeerQuery("b"), "a");
        var fromB = await PeerQueryHandler.HandleAsync(friends, directory, new PeerQuery("a"), "b");

        Assert.Equal(("192.168.1.2", (ushort)50002), (fromA.Ip, fromA.Port));
        Assert.Equal(("192.168.1.1", (ushort)50001), (fromB.Ip, fromB.Port));
    }
}
