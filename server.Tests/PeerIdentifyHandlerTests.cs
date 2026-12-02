using Peerline.Server.Handlers;
using Peerline.Server.Protocol;
using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 身份反查：只对好友作答，三种"查不到"对外同构。
/// </summary>
/// <remarks>
/// 这道接口是 P2P 被动方判断"连我的是谁"的唯一来源，口径写松了就等于把
/// 「指纹 → 用户」的映射开放给所有已登录用户。所以每一条失败路径都要单独断言，
/// 而且断言的必须是**相同的结果**（<c>UserId is null</c>），不是"大致差不多"。
/// </remarks>
public sealed class PeerIdentifyHandlerTests
{
    /// <summary>一张合法的指纹（64 位小写十六进制）。</summary>
    private static string Fingerprint(char c = 'a') => new(c, 64);

    private static EndpointEntry Entry(string fingerprint) => new("192.168.1.5", 51234, fingerprint);

    private static PeerIdentifyReq Req(string fingerprint) => new(fingerprint);

    /// <summary>缺省结果的统一断言：null，且不夹带任何身份线索。</summary>
    private static void AssertUnknown(PeerIdentify result) => Assert.Null(result.UserId);

    [Fact]
    public async Task 好友的指纹_返回该好友的userId()
    {
        var friends = new FakeFriendStore();
        var directory = new EndpointDirectory();
        friends.AddFriend("me", "peer");
        directory.Register("peer", Entry(Fingerprint('a')));

        var result = await PeerIdentifyHandler.HandleAsync(
            friends, directory, Req(Fingerprint('a')), "me", new IdentifyRateLimiter());

        Assert.Equal("peer", result.UserId);
    }

    [Fact]
    public async Task 非好友的指纹_返回缺省()
    {
        var friends = new FakeFriendStore();
        var directory = new EndpointDirectory();

        // 指纹在目录里查得到归属，但两个人没有关系。
        directory.Register("stranger", Entry(Fingerprint('b')));

        var result = await PeerIdentifyHandler.HandleAsync(
            friends, directory, Req(Fingerprint('b')), "me", new IdentifyRateLimiter());

        AssertUnknown(result);
    }

    [Fact]
    public async Task 只有待处理申请_不算好友_返回缺省()
    {
        var friends = new FakeFriendStore();
        var directory = new EndpointDirectory();
        directory.Register("pending", Entry(Fingerprint('c')));

        // 申请了但没同意：关系不成立，反查必须拒绝。
        // 这里若判成"好友"，等于让任何一个申过好友的人都能确认对方身份。
        friends.AddPending("pending", "me");

        var result = await PeerIdentifyHandler.HandleAsync(
            friends, directory, Req(Fingerprint('c')), "me", new IdentifyRateLimiter());

        AssertUnknown(result);
    }

    [Fact]
    public async Task 未登记的指纹_返回缺省且不查关系表()
    {
        var friends = new FakeFriendStore();
        var directory = new EndpointDirectory();

        var result = await PeerIdentifyHandler.HandleAsync(
            friends, directory, Req(Fingerprint('d')), "me", new IdentifyRateLimiter());

        AssertUnknown(result);

        // 目录里查不到人时不该再打一次库：反查是高频路径，而且这个分支
        // 天然是"猜指纹"的入口，让它顺手消耗一次数据库查询没有好处。
        Assert.Equal(0, friends.RelationQueryCalls);
    }

    [Fact]
    public async Task 自己的指纹_返回缺省()
    {
        var friends = new FakeFriendStore();
        var directory = new EndpointDirectory();
        directory.Register("me", Entry(Fingerprint('e')));

        // 自己反查自己没有任何合法用途；关系表里也不会存在"我是我的好友"。
        // 显式挡住，免得将来关系表出现自环时返回出自己的 id。
        var result = await PeerIdentifyHandler.HandleAsync(
            friends, directory, Req(Fingerprint('e')), "me", new IdentifyRateLimiter());

        AssertUnknown(result);
    }

    [Fact]
    public async Task 大写指纹_规范化后仍能命中()
    {
        var friends = new FakeFriendStore();
        var directory = new EndpointDirectory();
        friends.AddFriend("me", "peer");
        directory.Register("peer", Entry(Fingerprint('f')));

        // 客户端若发大写，原样比对会永远查不到，现象是"好友连不上"——
        // 而实际上指纹是同一张证书。两处都规范化才闭合。
        var result = await PeerIdentifyHandler.HandleAsync(
            friends, directory, Req(Fingerprint('f').ToUpperInvariant()), "me", new IdentifyRateLimiter());

        Assert.Equal("peer", result.UserId);
    }

    [Fact]
    public async Task 指纹为空_返回缺省而不抛异常()
    {
        var friends = new FakeFriendStore();
        var directory = new EndpointDirectory();

        // 会话的读循环只捕获特定异常类型，处理器抛出去会直接断会话。
        // 畸形请求应该被当作"无法确认"，而不是把连接搞崩。
        var result = await PeerIdentifyHandler.HandleAsync(
            friends, directory, Req("  "), "me", new IdentifyRateLimiter());

        AssertUnknown(result);
    }

    [Fact]
    public async Task 限流触发_仍返回缺省且不影响后续连接()
    {
        var friends = new FakeFriendStore();
        var directory = new EndpointDirectory();
        friends.AddFriend("me", "peer");
        directory.Register("peer", Entry(Fingerprint('a')));

        // 上限压到 2，省得测 30 次；窗口逻辑本身由 IdentifyRateLimiterTests 覆盖。
        var limiter = new IdentifyRateLimiter(limit: 2);

        var first = await PeerIdentifyHandler.HandleAsync(
            friends, directory, Req(Fingerprint('a')), "me", limiter);
        var second = await PeerIdentifyHandler.HandleAsync(
            friends, directory, Req(Fingerprint('a')), "me", limiter);
        var third = await PeerIdentifyHandler.HandleAsync(
            friends, directory, Req(Fingerprint('a')), "me", limiter);

        Assert.Equal("peer", first.UserId);
        Assert.Equal("peer", second.UserId);

        // 超限不是错误：被动方看到的只是"无法确认"，按 fail-closed 处理。
        AssertUnknown(third);
    }
}
