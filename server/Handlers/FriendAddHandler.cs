using Peerline.Server.Db;
using Peerline.Server.Protocol;

namespace Peerline.Server.Handlers;

/// <summary>处理一条好友申请的结果：回给申请方的应答，以及需要推给对方的通知。</summary>
/// <param name="Response">回给申请方的 <see cref="FriendAddResult"/>。</param>
/// <param name="Notification">对方在线时要推的 <see cref="FriendReq"/>；不需要推时为 <c>null</c>。</param>
/// <remarks>
/// 把「回执」与「推送」一起返回，是为了让处理器保持不碰网络：
/// 由 <c>Session</c> 决定目标是否在线、往哪条连接写。处理器也就仍然可以被单测直接调用。
/// </remarks>
internal sealed record FriendAddOutcome(IMessage Response, FriendReq? Notification);

/// <summary>
/// 发送好友申请：<c>FRIEND_ADD(11)</c> → <c>FRIEND_ADD_RESULT(62)</c>，并向对方推 <c>FRIEND_REQ(12)</c>。
/// </summary>
/// <remarks>
/// 校验顺序有意从「便宜且不碰库」到「昂贵」：格式 → 目标存在 → 关系 → 落库。
/// 加自己、验证消息超长这两类错误不该产生任何数据库往返。
///
/// <para>
/// 重复申请返回 1005 而不是静默成功：申请方需要知道「我上次点的按钮生效了」，
/// 否则界面会以为失败并让用户反复点。
/// </para>
/// </remarks>
internal static class FriendAddHandler
{
    /// <summary>验证消息上限，与 PRD FR-F2 一致。</summary>
    public const int MaxMessageLength = 100;

    /// <summary>处理一条 <c>FRIEND_ADD</c>。</summary>
    /// <param name="users">账号存储，用于确认目标存在、取申请人昵称。</param>
    /// <param name="friends">好友关系存储。</param>
    /// <param name="message">请求负载。</param>
    /// <param name="viewerId">申请人（来自已认证会话，不取自负载）。</param>
    /// <param name="cancellationToken">取消令牌。</param>
    public static async Task<FriendAddOutcome> HandleAsync(
        IUserStore users,
        IFriendStore friends,
        FriendAdd message,
        string viewerId,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(users);
        ArgumentNullException.ThrowIfNull(friends);
        ArgumentException.ThrowIfNullOrEmpty(viewerId);

        var toUserId = (message.ToUserId ?? string.Empty).Trim();
        var note = (message.Message ?? string.Empty).Trim();

        if (toUserId.Length == 0)
        {
            return Fail(ErrorCodes.InvalidInput, "目标用户无效");
        }

        if (string.Equals(toUserId, viewerId, StringComparison.Ordinal))
        {
            return Fail(ErrorCodes.InvalidInput, "不能添加自己为好友");
        }

        if (note.Length > MaxMessageLength)
        {
            return Fail(ErrorCodes.InvalidInput, $"验证消息最多 {MaxMessageLength} 个字符");
        }

        var target = await users.FindByUserIdAsync(toUserId, cancellationToken).ConfigureAwait(false);
        if (target is null)
        {
            return Fail(ErrorCodes.UserNotFound, "用户不存在");
        }

        var relations = await friends
            .GetRelationsAsync(viewerId, [toUserId], cancellationToken)
            .ConfigureAwait(false);

        var refusal = relations[toUserId] switch
        {
            Relation.Friend => "你们已经是好友",
            Relation.PendingOut => "已发送申请，请等待对方处理",
            // 对方先申请了我：这时正确的动作是去「新的朋友」同意，而不是再发一条反向申请。
            Relation.PendingIn => "对方已向你发送申请，请到「新的朋友」处理",
            _ => null,
        };

        if (refusal is not null)
        {
            return Fail(ErrorCodes.AlreadyFriendOrPending, refusal);
        }

        var request = new FriendRequestRecord
        {
            FromUserId = viewerId,
            ToUserId = toUserId,
            Message = note,
            Status = FriendRequestStatus.Pending,
            CreatedAt = DateTime.UtcNow,
        };

        try
        {
            await friends.InsertRequestAsync(request, cancellationToken).ConfigureAwait(false);
        }
        catch (DuplicateFriendRequestException)
        {
            // 并发双击：另一条请求刚刚抢先插入。对用户而言与「重复申请」没有区别。
            return Fail(ErrorCodes.AlreadyFriendOrPending, "已发送申请，请等待对方处理");
        }

        // 推送需要申请人昵称，取当前值而不是签发时的缓存——用户改了昵称，对方该看到新的。
        var me = await users.FindByUserIdAsync(viewerId, cancellationToken).ConfigureAwait(false);
        var notification = new FriendReq(viewerId, me?.Nickname ?? string.Empty, note);

        return new FriendAddOutcome(new FriendAddResult(true), notification);
    }

    private static FriendAddOutcome Fail(ushort code, string message)
        => new(new FriendAddResult(false, code, message), null);
}
