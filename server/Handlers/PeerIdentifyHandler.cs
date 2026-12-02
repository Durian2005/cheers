using Peerline.Server.Db;
using Peerline.Server.Protocol;
using Peerline.Server.Security;

namespace Peerline.Server.Handlers;

/// <summary>
/// 反查证书指纹归属：<c>PEER_IDENTIFY_REQ(50)</c> → <c>PEER_IDENTIFY(51)</c>。协议 §3.2 / §7.2。
/// </summary>
/// <remarks>
/// P2P 的被动方（TLS 服务端角色）握完手只拿到一张证书，拿不到任何身份。它必须回来问服务端
/// 「这个指纹是谁的」，再与对端 <c>HELLO.userId</c> 比对。所以这道反查是**双向认证的另一半**，
/// 不是可选优化。
///
/// <para>
/// 三条口径在这里定死：
/// <list type="number">
/// <item>
/// <b>只对好友作答</b>。指纹能查到归属、但请求者跟这个人不是好友 → 返回缺省。
/// 否则这个接口就成了「指纹 → 用户」的映射器：指纹虽然不可枚举，但它会把一个人的身份
/// 泄露给关系之外的人。
/// </item>
/// <item>
/// <b>三种"查不到"对外完全同构</b>：非好友、从未上报端点、对方已下线，全部返回缺省
/// <c>userId</c>。只要区分开，就等于告诉对方"这个指纹确实存在于系统中"。
/// </item>
/// <item>
/// <b>限流触发也返回缺省</b>，不回错误码、不断连接。被动方看到的就是"无法确认"，
/// 按 fail-closed 处理即可；为这个场景加错误码只会让客户端多写一条分支。
/// </item>
/// </list>
/// </para>
/// </remarks>
internal static class PeerIdentifyHandler
{
    /// <summary>日志里保留的指纹前缀长度。全量指纹不落日志（协议 §7.3）。</summary>
    private const int FingerprintLogPrefix = 8;

    /// <summary>
    /// 处理一条反查请求。
    /// </summary>
    /// <param name="friends">好友关系存储。</param>
    /// <param name="directory">端点目录（内含指纹 → userId 反向索引）。</param>
    /// <param name="request">反查请求。</param>
    /// <param name="viewerId">请求者，来自已认证会话——**不接受**请求体自带身份。</param>
    /// <param name="limiter">本会话的限流器。</param>
    /// <param name="cancellationToken">取消令牌。</param>
    public static async Task<PeerIdentify> HandleAsync(
        IFriendStore friends,
        EndpointDirectory directory,
        PeerIdentifyReq request,
        string viewerId,
        IdentifyRateLimiter limiter,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(friends);
        ArgumentNullException.ThrowIfNull(directory);
        ArgumentNullException.ThrowIfNull(request);
        ArgumentException.ThrowIfNullOrEmpty(viewerId);
        ArgumentNullException.ThrowIfNull(limiter);

        if (!limiter.TryAcquire())
        {
            Console.WriteLine($"[peerline] 反查被限流（viewer={viewerId}）");
            return Unknown();
        }

        // 指纹在登记时统一转成了小写（EndpointHandler）。这里同样规范化，
        // 否则客户端发大写就永远查不到，而现象是"好友连不上"，很难查。
        var fingerprint = request.CertFingerprint?.Trim().ToLowerInvariant();

        if (string.IsNullOrEmpty(fingerprint))
        {
            Console.WriteLine($"[peerline] 反查缺参数：指纹为空（viewer={viewerId}）");
            return Unknown();
        }

        // 查不到 = 从未上报端点或对方已下线。与"非好友"共用同一个出口，日志里也不细分，
        // 免得运维顺手把区分信息写进别的地方。
        var ownerId = directory.FindUserByFingerprint(fingerprint);
        if (ownerId is null || string.Equals(ownerId, viewerId, StringComparison.Ordinal))
        {
            Console.WriteLine(
                $"[peerline] 反查未命中（viewer={viewerId}, fp={Prefix(fingerprint)}）");
            return Unknown();
        }

        // 关系表只有一个真源：复用批量接口，不新加 AreFriendsAsync（多一个入口就多一处口径）。
        var relations = await friends
            .GetRelationsAsync(viewerId, [ownerId], cancellationToken)
            .ConfigureAwait(false);

        if (!relations.TryGetValue(ownerId, out var relation) || relation != Relation.Friend)
        {
            // 指纹存在但关系不成立：对外与"查不到"逐字节相同。
            Console.WriteLine(
                $"[peerline] 反查拒绝：非好友（viewer={viewerId}, fp={Prefix(fingerprint)}）");
            return Unknown();
        }

        Console.WriteLine(
            $"[peerline] 反查命中（viewer={viewerId}, peer={ownerId}, fp={Prefix(fingerprint)}）");

        return new PeerIdentify(ownerId);
    }

    /// <summary>无法确认。所有失败路径共用，保证对外同构。</summary>
    private static PeerIdentify Unknown() => new(UserId: null);

    /// <summary>取指纹前 8 位用于日志。</summary>
    private static string Prefix(string fingerprint) =>
        fingerprint.Length <= FingerprintLogPrefix ? fingerprint : fingerprint[..FingerprintLogPrefix];
}
