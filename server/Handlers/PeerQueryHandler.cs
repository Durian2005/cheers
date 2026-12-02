using Peerline.Server.Db;
using Peerline.Server.Protocol;
using Peerline.Server.Security;

namespace Peerline.Server.Handlers;

/// <summary>
/// 查询对端直连端点：<c>PEER_QUERY(16)</c> → <c>PEER_ENDPOINT(17)</c>。
/// </summary>
/// <remarks>
/// 这道查询是"把好友引到某个地址"的唯一入口，所以只给**好友**返回 ip / port / 指纹。
/// 非好友一律 <c>online = false</c> 且三个字段为空——要守的是端点信息，不是"这个人是否存在"：
/// 存在性本来就不是秘密（搜索功能按用户名返回结果），在这里做模糊化没有意义。
///
/// <para>
/// 这个帧**没有错误码字段**（<see cref="PeerEndpoint"/> 就是"在线与否 + 端点"三件套），
/// 所以"查无此人"与"对方没上报端点"都由 <c>online = false</c> 表达。
/// 客户端对这两种情况的处置本来就相同：提示"对方不在线，无法直连"。
/// </para>
/// </remarks>
internal static class PeerQueryHandler
{
    /// <summary>
    /// 处理一条端点查询。
    /// </summary>
    /// <param name="friends">好友关系存储，用于判定是否好友。</param>
    /// <param name="directory">端点目录，事实来源。</param>
    /// <param name="query">查询请求。</param>
    /// <param name="viewerId">请求者，来自已认证会话——**不接受**请求体里自带身份。</param>
    /// <param name="cancellationToken">取消令牌。</param>
    public static async Task<PeerEndpoint> HandleAsync(
        IFriendStore friends,
        EndpointDirectory directory,
        PeerQuery query,
        string viewerId,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(friends);
        ArgumentNullException.ThrowIfNull(directory);
        ArgumentNullException.ThrowIfNull(query);
        ArgumentException.ThrowIfNullOrEmpty(viewerId);

        // 一次关系查询判好友。复用批量接口而不是新加 AreFriendsAsync：
        // 关系表只有一个真源，多一个入口就多一处口径可能不一致。
        var relations = await friends
            .GetRelationsAsync(viewerId, [query.UserId], cancellationToken)
            .ConfigureAwait(false);

        if (!relations.TryGetValue(query.UserId, out var relation) || relation != Relation.Friend)
        {
            return new PeerEndpoint(query.UserId, Online: false);
        }

        if (!directory.TryGet(userId: query.UserId, out var endpoint))
        {
            // 是好友，但还没上报端点（刚登录、或 P2P 监听器没起来）。
            return new PeerEndpoint(query.UserId, Online: false);
        }

        return new PeerEndpoint(
            query.UserId,
            Online: true,
            Ip: endpoint.Ip,
            Port: endpoint.Port,
            CertFingerprint: endpoint.CertFingerprint);
    }
}
