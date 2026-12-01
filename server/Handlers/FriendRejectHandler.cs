using Peerline.Server.Db;
using Peerline.Server.Protocol;

namespace Peerline.Server.Handlers;

/// <summary>
/// 拒绝好友申请：<c>FRIEND_REJECT(64)</c> → <c>FRIEND_REJECT_RESULT(65)</c>。
/// </summary>
/// <remarks>
/// **不通知申请方**（FR-F3）：被拒的人在界面上什么都不会看到，该申请对他自然消失。
/// 协议里也没有「你被拒了」这种帧——那既伤人也不必要。
///
/// <para>
/// 拒绝方仍然需要结果帧：申请可能已被对方撤销或已被自己处理过，
/// 界面要知道「没删成」，否则本地白删一条、下次刷新又冒出来。
/// </para>
/// </remarks>
internal static class FriendRejectHandler
{
    /// <summary>处理一条拒绝请求。</summary>
    /// <param name="friends">好友关系存储。</param>
    /// <param name="message">请求负载。</param>
    /// <param name="viewerId">拒绝方（来自已认证会话）。</param>
    /// <param name="cancellationToken">取消令牌。</param>
    public static async Task<IMessage> HandleAsync(
        IFriendStore friends,
        FriendReject message,
        string viewerId,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(friends);
        ArgumentException.ThrowIfNullOrEmpty(viewerId);

        var fromUserId = (message.FromUserId ?? string.Empty).Trim();
        if (fromUserId.Length == 0)
        {
            return new FriendRejectResult(false, ErrorCodes.InvalidInput, "申请人无效");
        }

        var rejected = await friends
            .RejectRequestAsync(fromUserId, viewerId, DateTime.UtcNow, cancellationToken)
            .ConfigureAwait(false);

        return rejected
            ? new FriendRejectResult(true)
            : new FriendRejectResult(false, ErrorCodes.AlreadyFriendOrPending, "该申请已处理或不存在");
    }
}
