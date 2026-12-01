using Peerline.Server.Db;
using Peerline.Server.Protocol;

namespace Peerline.Server.Handlers;

/// <summary>
/// 待处理好友申请列表：<c>FRIEND_PENDING_REQ(60)</c> → <c>FRIEND_PENDING(61)</c>。
/// </summary>
/// <remarks>
/// 这条链路补的是 <c>FRIEND_REQ(12)</c> 的盲区：那条推送只在对方在线时到达，
/// 用户离线期间收到的申请如果只靠推送，就永远看不到。所以客户端登录后会主动拉一次。
///
/// <para>
/// 昵称/头像/签名**不冗余进申请记录**：申请人随时可能改资料，
/// 列表每次都要显示最新值，所以读的时候才按 id 批量补齐。
/// </para>
/// </remarks>
internal static class FriendPendingHandler
{
    /// <summary>单次最多返回的申请条数。</summary>
    public const int MaxItems = 50;

    /// <summary>处理一条待处理列表请求。</summary>
    /// <param name="friends">好友关系存储，提供申请记录。</param>
    /// <param name="users">账号存储，用于补齐申请人资料。</param>
    /// <param name="viewerId">请求者（来自已认证会话）。</param>
    /// <param name="cancellationToken">取消令牌。</param>
    public static async Task<IMessage> HandleAsync(
        IFriendStore friends,
        IUserStore users,
        string viewerId,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(friends);
        ArgumentNullException.ThrowIfNull(users);
        ArgumentException.ThrowIfNullOrEmpty(viewerId);

        var requests = await friends
            .ListPendingAsync(viewerId, MaxItems, cancellationToken)
            .ConfigureAwait(false);

        if (requests.Count == 0)
        {
            return new FriendPending([]);
        }

        // 一次批量取资料。同一个人可能申请过一次就够，Distinct 避免重复 id 进 $in。
        var applicantIds = requests
            .Select(r => r.FromUserId)
            .Distinct(StringComparer.Ordinal)
            .ToArray();

        var profiles = await users.FindByIdsAsync(applicantIds, cancellationToken).ConfigureAwait(false);
        var byId = profiles.ToDictionary(u => u.UserId, StringComparer.Ordinal);

        var items = requests
            .Select(request =>
            {
                // 申请人账号被删（理论路径）：昵称留空，界面显示「未知用户」，
                // 不能让一条脏记录把整个列表打成 500。
                byId.TryGetValue(request.FromUserId, out var profile);

                return new PendingItem(
                    request.FromUserId,
                    profile?.Nickname ?? string.Empty,
                    ToUnixSeconds(request.CreatedAt),
                    profile?.Avatar,
                    profile?.Signature,
                    request.Message);
            })
            .ToArray();

        return new FriendPending(items);
    }

    /// <summary>把 UTC 时间换成 Unix 秒。协议里所有时间字段都是秒，不传 DateTime。</summary>
    private static long ToUnixSeconds(DateTime at)
        // Mongo 驱动返回的 Kind 可能是 Unspecified，不 SpecifyKind 会被当成本地时间换算，
        // 在东八区就会整体偏 8 小时。
        => new DateTimeOffset(DateTime.SpecifyKind(at, DateTimeKind.Utc)).ToUnixTimeSeconds();
}
