using Peerline.Server.Db;
using Peerline.Server.Protocol;

namespace Peerline.Server.Handlers;

/// <summary>
/// 同意好友申请的结果：回执 + 两条 <c>FRIEND_ADDED</c> 通知。
/// </summary>
/// <param name="Response">回给同意方的 <see cref="FriendAcceptResult"/>。</param>
/// <param name="SelfNotification">发给同意方自己的 <c>FRIEND_ADDED</c>，让本地列表直接插一条；失败时为 <c>null</c>。</param>
/// <param name="PeerUserId">要通知的申请方 id；失败时为 <c>null</c>。</param>
/// <param name="PeerNotification">推给申请方的 <c>FRIEND_ADDED</c>；失败时为 <c>null</c>。</param>
/// <remarks>
/// 两条通知内容不同：同意方要看到申请人的资料，申请方要看到同意方的资料。
/// 用同一个消息类型（协议 §3 已写明 <c>FRIEND_ADDED</c> 双方都会收到），
/// 客户端因此只需要一套处理逻辑。
/// </remarks>
internal sealed record FriendAcceptOutcome(
    IMessage Response,
    FriendAdded? SelfNotification,
    string? PeerUserId,
    FriendAdded? PeerNotification);

/// <summary>
/// 同意好友申请：<c>FRIEND_ACCEPT(13)</c> → <c>FRIEND_ACCEPT_RESULT(63)</c> + 双向 <c>FRIEND_ADDED(14)</c>。
/// </summary>
/// <remarks>
/// 重复处理返回 1005 而不是静默成功：同一张申请点两次，第二次必须告诉用户「已经处理过了」，
/// 否则界面会把「没反应」当成网络故障。
/// </remarks>
internal static class FriendAcceptHandler
{
    /// <summary>处理一条同意请求。</summary>
    /// <param name="users">账号存储，用于取双方资料。</param>
    /// <param name="friends">好友关系存储。</param>
    /// <param name="message">请求负载。</param>
    /// <param name="viewerId">同意方（来自已认证会话）。</param>
    /// <param name="isOnline">查某人是否在线，用于填充 <see cref="FriendItem.Online"/>。</param>
    /// <param name="cancellationToken">取消令牌。</param>
    public static async Task<FriendAcceptOutcome> HandleAsync(
        IUserStore users,
        IFriendStore friends,
        FriendAccept message,
        string viewerId,
        Func<string, bool> isOnline,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(users);
        ArgumentNullException.ThrowIfNull(friends);
        ArgumentNullException.ThrowIfNull(isOnline);
        ArgumentException.ThrowIfNullOrEmpty(viewerId);

        var fromUserId = (message.FromUserId ?? string.Empty).Trim();
        if (fromUserId.Length == 0)
        {
            return Fail(ErrorCodes.InvalidInput, "申请人无效");
        }

        var accepted = await friends
            .AcceptRequestAsync(fromUserId, viewerId, DateTime.UtcNow, cancellationToken)
            .ConfigureAwait(false);

        if (!accepted)
        {
            return Fail(ErrorCodes.AlreadyFriendOrPending, "该申请已处理或不存在");
        }

        // 双方资料各查一次。两个人都是单键查询，比一次批量更直白。
        var applicant = await users.FindByUserIdAsync(fromUserId, cancellationToken).ConfigureAwait(false);
        var me = await users.FindByUserIdAsync(viewerId, cancellationToken).ConfigureAwait(false);

        var applicantItem = new FriendItem(
            fromUserId,
            applicant?.Nickname ?? string.Empty,
            isOnline(fromUserId),
            applicant?.Avatar,
            applicant?.Signature);

        var selfItem = new FriendItem(
            viewerId,
            me?.Nickname ?? string.Empty,
            isOnline(viewerId),
            me?.Avatar,
            me?.Signature);

        return new FriendAcceptOutcome(
            new FriendAcceptResult(true),
            new FriendAdded(applicantItem),
            fromUserId,
            new FriendAdded(selfItem));
    }

    private static FriendAcceptOutcome Fail(ushort code, string message)
        => new(new FriendAcceptResult(false, code, message), null, null, null);
}
