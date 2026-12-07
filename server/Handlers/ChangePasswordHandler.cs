using Peerline.Server.Db;
using Peerline.Server.Protocol;
using Peerline.Server.Security;

namespace Peerline.Server.Handlers;

/// <summary>
/// 改密码：<c>CHANGE_PASSWORD(74)</c> → <c>CHANGE_PASSWORD_RESULT(75)</c>。
/// </summary>
/// <remarks>
/// 判定顺序固定为「格式 → 新旧是否相同 → 旧密码 → 落库」：格式非法和"没改"这两种请求
/// 连库都不该碰；旧密码校验必须查库拿到当前 <c>passwordHash</c>。
/// <para>
/// token 撤销不在这里做，由 <see cref="Session"/> 在成功后执行——
/// 那是"本连接还需不需要活着"的传输层决定，放进处理器会让单测被迫构造一个会话。
/// </para>
/// 本类只做判定与落库、不直接发帧：返回值设计让单测不需要真实 socket 与写队列。
/// </remarks>
internal static class ChangePasswordHandler
{
    /// <summary>处理一条 CHANGE_PASSWORD，返回应答帧（调用方负责发送与撤销 token）。</summary>
    /// <param name="store">账号存储。</param>
    /// <param name="userId">本连接绑定的账号 id（来自 token，不来自 payload）。</param>
    /// <param name="message">请求体：新旧两段 stage1。</param>
    /// <param name="cancellationToken">取消标记。</param>
    public static async Task<ChangePasswordResult> HandleAsync(
        IUserStore store,
        string userId,
        ChangePassword message,
        CancellationToken cancellationToken = default)
    {
        // 两段都必须是合法的 stage1：旧的那段要拿去重算哈希，格式不对连比对都没有意义。
        if (!PasswordHasher.IsWellFormed(message.OldStage1) ||
            !PasswordHasher.IsWellFormed(message.NewStage1))
        {
            return Fail(ErrorCodes.InvalidInput, "密码格式非法");
        }

        // 新旧 stage1 相同意味着盐和密码都没变（盐由编号派生，编号不变）。放行等于让用户
        // 以为改了密码，实际凭据一个字节都没动。
        if (string.Equals(message.OldStage1, message.NewStage1, StringComparison.Ordinal))
        {
            return Fail(ErrorCodes.InvalidInput, "新密码不能与旧密码相同");
        }

        var user = await store.FindByUserIdAsync(userId, cancellationToken).ConfigureAwait(false);
        if (user is null)
        {
            // 会话绑定的账号被删了：对客户端就是"身份失效"，回 1003 让它重新登录。
            return Fail(ErrorCodes.InvalidToken, "账号不存在，请重新登录");
        }

        if (!PasswordHasher.Verify(message.OldStage1, user.PasswordHash))
        {
            // 与登录失败同码：已登录状态下猜旧密码，也不该得到"这个账号存在"之外的额外信息。
            return Fail(ErrorCodes.BadCredentials, "旧密码不正确");
        }

        // 第二段哈希带随机盐，同样的 stage1 每次落库值都不同——这正是数据库泄露后
        // 拿到的串不能直接重放登录的原因（data-model §5）。
        var newHash = PasswordHasher.SecondHash(message.NewStage1);

        if (!await store.UpdatePasswordAsync(userId, newHash, cancellationToken).ConfigureAwait(false))
        {
            return Fail(ErrorCodes.InvalidToken, "账号不存在，请重新登录");
        }

        return new ChangePasswordResult(true);
    }

    private static ChangePasswordResult Fail(ushort code, string message)
        => new(false, code, message);
}
