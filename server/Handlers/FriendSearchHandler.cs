using Peerline.Server.Db;
using Peerline.Server.Protocol;

namespace Peerline.Server.Handlers;

/// <summary>
/// 搜索用户：<c>FRIEND_SEARCH(9)</c> → <c>FRIEND_SEARCH_RESULT(10)</c>。
/// </summary>
/// <remarks>
/// 分两层职责：存储层只负责「用户名匹配」，本层负责「排除自己 + 标注关系」。
/// 这样换搜索算法（前缀 → 拼音 → 全文）不用动关系判定，也没把好友表塞进账号存储里。
///
/// <para>
/// 搜索**永远不返回错误帧**：关键词为空、超长、没有命中，一律给空列表。
/// 搜索是高频输入框动作，每次击键都可能触发一次；为「空关键词」回错误会让界面
/// 在用户还没打完字时就闪一次报错。
/// </para>
/// </remarks>
internal static class FriendSearchHandler
{
    /// <summary>单次搜索最多返回条数。</summary>
    public const int MaxResults = 20;

    /// <summary>关键词最大长度，与 username 的长度上限一致。</summary>
    public const int MaxKeywordLength = 20;

    /// <summary>处理一条搜索请求。</summary>
    /// <param name="users">账号存储。</param>
    /// <param name="friends">好友关系存储，用于标注 <c>relation</c>。</param>
    /// <param name="message">请求负载。</param>
    /// <param name="viewerId">发起搜索的人（来自已认证会话，不取自负载）。</param>
    /// <param name="cancellationToken">取消令牌。</param>
    public static async Task<IMessage> HandleAsync(
        IUserStore users,
        IFriendStore friends,
        FriendSearch message,
        string viewerId,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(users);
        ArgumentNullException.ThrowIfNull(friends);
        ArgumentException.ThrowIfNullOrEmpty(viewerId);

        // 搜索键就是账号编号，与登录同一套归一化：用户抄成小写 `u-2026-0001` 也要能搜到。
        var keyword = AccountNumber.Normalize(message.Keyword ?? string.Empty);

        // 空关键词不查库：`^` + 空串等于全表扫描，一个空请求就能把整张 users 拉出来。
        // 超长同样直接回空——编号最长十几位（`202600001`），超过上限必然无匹配。
        if (keyword.Length == 0 || keyword.Length > MaxKeywordLength)
        {
            return new FriendSearchResult([]);
        }

        var candidates = await users
            .SearchByUsernamePrefixAsync(keyword, MaxResults, cancellationToken)
            .ConfigureAwait(false);

        // 结果排除自己（FR-F1）。存储层不知道「我是谁」，这一层才知道。
        var others = candidates
            .Where(u => !string.Equals(u.UserId, viewerId, StringComparison.Ordinal))
            .ToList();

        if (others.Count == 0)
        {
            return new FriendSearchResult([]);
        }

        var relations = await friends
            .GetRelationsAsync(viewerId, others.Select(u => u.UserId).ToArray(), cancellationToken)
            .ConfigureAwait(false);

        var items = others
            .Select(u => new SearchItem(u.UserId, u.Nickname, relations[u.UserId], u.Avatar, u.Username))
            .ToArray();

        return new FriendSearchResult(items);
    }
}
