using Peerline.Server.Db;
using Peerline.Server.Protocol;

namespace Peerline.Server.Handlers;

/// <summary>
/// 好友列表：<c>FRIEND_LIST_REQ(7)</c> → <c>FRIEND_LIST(8)</c>。
/// </summary>
/// <remarks>
/// 只给数据，不排序：在线优先 + 同状态按昵称是**展示规则**，
/// 放在客户端做，改排序不用动协议、不用重发版本。
///
/// <para>
/// <c>online</c> 从会话层的在线目录取，**不落库**——在线状态是秒级变化的，
/// 写进 <c>online_sessions</c> 再读出来，读到的必然是过期值。
/// </para>
/// </remarks>
internal static class FriendListHandler
{
    /// <summary>处理一条好友列表请求。</summary>
    /// <param name="friends">好友关系存储，提供好友 id。</param>
    /// <param name="users">账号存储，用于补齐昵称/头像/签名。</param>
    /// <param name="viewerId">请求者（来自已认证会话）。</param>
    /// <param name="isOnline">查某人是否在线。</param>
    /// <param name="cancellationToken">取消令牌。</param>
    public static async Task<IMessage> HandleAsync(
        IFriendStore friends,
        IUserStore users,
        string viewerId,
        Func<string, bool> isOnline,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(friends);
        ArgumentNullException.ThrowIfNull(users);
        ArgumentNullException.ThrowIfNull(isOnline);
        ArgumentException.ThrowIfNullOrEmpty(viewerId);

        var friendIds = await friends.ListFriendIdsAsync(viewerId, cancellationToken).ConfigureAwait(false);
        if (friendIds.Count == 0)
        {
            return new FriendList([]);
        }

        var profiles = await users.FindByIdsAsync(friendIds, cancellationToken).ConfigureAwait(false);

        // 账号被删的好友（理论路径）会在这里自然消失：关系记录还在，但人已经查不到了。
        // 不做补位、不造空昵称——列表里出现一个「未知用户」比少一个人更让人困惑。
        var items = profiles
            .Select(u => new FriendItem(
                u.UserId,
                u.Nickname,
                isOnline(u.UserId),
                u.Avatar,
                u.Signature))
            .ToArray();

        return new FriendList(items);
    }
}
