using System.Threading.Channels;
using Peerline.Server.Db;
using Peerline.Server.Protocol;

namespace Peerline.Server.Security;

/// <summary>
/// 在线状态广播：某人上/下线时，只通知他的好友。
/// </summary>
/// <remarks>
/// 范围必须是「他的好友」而不是「所有人」：全量广播在好友关系成型后就是信息泄露——
/// 一个陌生人能看到你几点上线、几点离线。查好友表是一次单键索引查询，成本可接受。
///
/// <para>
/// 逐条投递到每个在线好友的会话写队列。好友数在个人 IM 里是几十的量级，
/// 一次查询 + 几十次入队，不需要批量优化；真到上千好友再考虑合并推送。
/// </para>
///
/// <para>
/// **不抛异常**：这个方法在会话的 <c>finally</c> 里被调用（用户下线时），
/// 那里抛异常会把别人的会话状态搞乱，还会掩盖真正的断开原因。
/// </para>
/// </remarks>
internal sealed class FriendPresenceNotifier(IFriendStore friends, SessionRegistry registry) : IPresenceNotifier
{
    /// <inheritdoc/>
    public async ValueTask NotifyAsync(string userId, bool online, CancellationToken cancellationToken)
    {
        ArgumentException.ThrowIfNullOrEmpty(userId);
        ArgumentNullException.ThrowIfNull(friends);
        ArgumentNullException.ThrowIfNull(registry);

        var friendIds = await friends.ListFriendIdsAsync(userId, cancellationToken).ConfigureAwait(false);
        if (friendIds.Count == 0)
        {
            return;
        }

        // 同一条消息对象可以复用：编码发生在各会话的 SendAsync 里，不共享可变状态。
        var presence = new Presence(userId, online);

        foreach (var friendId in friendIds)
        {
            var session = registry.Find(friendId);

            // 好友不在线就没有可投递的通道。他下次登录会重新拉一次 FRIEND_LIST，
            // 不会因为错过这条推送而显示错误状态。
            if (session is null)
            {
                continue;
            }

            try
            {
                await session.SendAsync(presence, cancellationToken).ConfigureAwait(false);
            }
            catch (ChannelClosedException)
            {
                // 好友恰好在这一瞬间断开：与「不在线」等价，忽略即可。
            }
        }
    }
}
