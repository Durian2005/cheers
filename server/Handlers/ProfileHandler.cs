using System.Text.RegularExpressions;
using Peerline.Server.Db;
using Peerline.Server.Protocol;

namespace Peerline.Server.Handlers;

/// <summary>
/// 资料更新的处理结果：回给本人的应答 + 需要收到 <see cref="FriendProfile"/> 的好友。
/// </summary>
/// <param name="Response">回给本人的 <see cref="ProfileUpdated"/>。</param>
/// <param name="Notification">推给好友的资料变更；失败时为 <c>null</c>。</param>
/// <param name="FriendIds">候选推送对象（好友全量）。是否真的发出由会话层按在线目录投递决定。</param>
/// <remarks>
/// 这里不判在线：<c>PushAsync</c> 本来就会按在线目录投递、离线即丢弃。
/// 在处理器里再判一次，等于把"谁在线"这份状态复制两份，迟早不一致。
/// </remarks>
internal sealed record ProfileUpdateOutcome(
    IMessage Response,
    FriendProfile? Notification,
    IReadOnlyList<string> FriendIds);

/// <summary>
/// 资料更新：<c>PROFILE_UPDATE(70)</c> → 校验 → 落库 → <c>PROFILE_UPDATED(71)</c> + 好友 <c>FRIEND_PROFILE(66)</c>。
/// </summary>
/// <remarks>
/// 顺序固定为「校验 → 落库 → 再推送」：推送失败只影响好友看到新昵称的时间，
/// 不影响本人保存成功。反过来（先推送后落库）会出现"好友看到新名字、自己库里还是旧的"。
/// <para>
/// 只做判定与存储调用，不发帧：响应由 <see cref="Session"/> 发出，
/// 这样单测不需要真实 socket 与写队列。
/// </para>
/// </remarks>
internal static partial class ProfileHandler
{
    /// <summary>昵称长度上限（data-model §2.1）。</summary>
    private const int MaxNicknameLength = 24;

    /// <summary>签名长度上限（data-model §2.1）。</summary>
    private const int MaxSignatureLength = 60;

    /// <summary>
    /// 自定义头像 data URI 的长度上限（48 KB，含前缀）。
    /// </summary>
    /// <remarks>
    /// 客户端压到 160×160 JPEG 后约 10–14 KB，这里留的是余量与防滥用空间。
    /// 上限的意义不只是数据库体积：头像会随 <c>FRIEND_LIST</c> / <c>FRIEND_PENDING</c>
    /// 等列表帧逐条下发，单条放大十倍就等于列表放大十倍。
    /// </remarks>
    private const int MaxAvatarLength = 48 * 1024;

    /// <summary>内置头像编号：<c>a1</c>…<c>a12</c>。</summary>
    [GeneratedRegex("^a([1-9]|1[0-2])$")]
    private static partial Regex AvatarRegex();

    /// <summary>
    /// 自定义头像：<c>data:image/{jpeg|png|webp};base64,&lt;payload&gt;</c>。
    /// </summary>
    /// <remarks>
    /// 白名单只列这三种格式，**不含 <c>image/svg+xml</c>**：SVG 可以内嵌脚本，
    /// 而客户端用 <c>&lt;img src&gt;</c> 渲染头像，放行等于把「换头像」变成一条存储型 XSS 路径。
    /// 这条不能只靠客户端过滤——绕过前端直接发帧是可行的。
    /// <para>
    /// 字符集也一并限死（base64 字母表 + 末尾 padding）：服务端不解码图片，
    /// 但至少要保证存进库里的东西长得像一张图，而不是一段任意文本。
    /// </para>
    /// </remarks>
    [GeneratedRegex("^data:image/(jpeg|png|webp);base64,[A-Za-z0-9+/]+={0,2}$")]
    private static partial Regex CustomAvatarRegex();

    /// <summary>
    /// 头像取值是否合法：内置编号，或长度合规的自定义图片 data URI。
    /// </summary>
    /// <remarks>
    /// **先判长度再跑正则**：超长输入是最容易构造的滥用方式，挡在便宜的那一步，
    /// 不让正则去啃一个几 MB 的字符串。
    /// </remarks>
    private static bool IsValidAvatar(string avatar)
    {
        if (AvatarRegex().IsMatch(avatar))
        {
            return true;
        }

        return avatar.Length <= MaxAvatarLength && CustomAvatarRegex().IsMatch(avatar);
    }

    /// <summary>处理一条资料更新请求。</summary>
    /// <param name="users">账号存储。</param>
    /// <param name="friends">好友关系存储，用于取推送对象。</param>
    /// <param name="message">请求负载，三个字段都可选。</param>
    /// <param name="viewerId">本人 userId（来自已认证会话）。</param>
    /// <param name="cancellationToken">取消令牌。</param>
    public static async Task<ProfileUpdateOutcome> HandleAsync(
        IUserStore users,
        IFriendStore friends,
        ProfileUpdate message,
        string viewerId,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(users);
        ArgumentNullException.ThrowIfNull(friends);
        ArgumentNullException.ThrowIfNull(message);
        ArgumentException.ThrowIfNullOrEmpty(viewerId);

        // 收尾去空格：输入框难免带出首尾空白，按 trim 后的口径校验与落库，
        // 否则" 张三 "与"张三"在昵称长度上算两个东西。
        var nickname = message.Nickname?.Trim();
        var signature = message.Signature?.Trim();
        var avatar = message.Avatar?.Trim();

        // 三项全缺省是客户端 bug，不是 no-op：静默成功会让"保存按钮点了没反应"
        // 变成正常路径，用户无法与网络故障区分。
        if (nickname is null && signature is null && avatar is null)
        {
            return Fail(ErrorCodes.InvalidInput, "没有需要保存的字段");
        }

        if (nickname is not null && nickname.Length is < 1 or > MaxNicknameLength)
        {
            return Fail(ErrorCodes.InvalidInput, $"昵称长度非法（1–{MaxNicknameLength} 字符）");
        }

        // 签名允许为空串（表示清空），只挡超长。
        if (signature is not null && signature.Length > MaxSignatureLength)
        {
            return Fail(ErrorCodes.InvalidInput, $"签名过长（不超过 {MaxSignatureLength} 字符）");
        }

        if (avatar is not null && !IsValidAvatar(avatar))
        {
            return Fail(ErrorCodes.InvalidInput, "头像取值非法（内置头像 a1–a12，或 jpeg/png/webp 图片）");
        }

        var updated = await users
            .UpdateProfileAsync(viewerId, nickname, signature, avatar, cancellationToken)
            .ConfigureAwait(false);

        if (updated is null)
        {
            // 会话已认证却查不到账号，只可能是账号被删（本期无删号）。
            // 按「用户不存在」回，客户端据此回到登录页，而不是显示"保存失败"让人反复重试。
            return Fail(ErrorCodes.UserNotFound, "账号不存在");
        }

        var self = new ProfileUser(updated.Nickname, updated.Avatar, updated.Signature);
        var friendIds = await friends.ListFriendIdsAsync(viewerId, cancellationToken).ConfigureAwait(false);

        return new ProfileUpdateOutcome(
            new ProfileUpdated(Ok: true, User: self),
            new FriendProfile(updated.UserId, updated.Nickname, updated.Avatar, updated.Signature),
            friendIds);
    }

    private static ProfileUpdateOutcome Fail(ushort code, string message)
        => new(new ProfileUpdated(Ok: false, Code: code, Message: message), null, []);
}
