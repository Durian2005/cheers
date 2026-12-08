using Peerline.Server.Db;
using Peerline.Server.Protocol;
using Peerline.Server.Security;

namespace Peerline.Server.Handlers;

/// <summary>
/// 登录处理：<c>LOGIN(2)</c> → <c>LOGIN_OK(3)</c> / <c>LOGIN_ERR(3)</c>。
/// </summary>
/// <remarks>
/// 安全要点（AGENTS §11 / FR-A2）：
/// 1. **不存在与密码错必须同一个响应**——两条路径共用同一个工厂方法产出 1001，
///    逐字符一致；测试直接比对序列化后的 JSON 串，文案手滑漂移会当场红。
/// 2. **时序对齐**——用户不存在时也要对着 dummy 落库串跑一遍完整 PBKDF2，
///    否则「查库快、算哈希慢」的时间差本身就在枚举用户名。
/// 3. 收到的 stage1 是垃圾返回 false，不抛异常（直连 TCP 的攻击者可以发任何字节）；
///    落库串损坏则记日志按密码错处理——那是数据完整性问题，不能把堆栈泄露给对端。
/// 本类只判定不做 I/O（响应由 <see cref="Session"/> 发出），与 RegisterHandler 同一套设计。
/// </remarks>
internal static class LoginHandler
{
    /// <summary>两条失败路径共用的响应体。任何人都不得在此之外另写 1001 文案。</summary>
    private static LoginErr BadCredentials() => new(ErrorCodes.BadCredentials, "用户名或密码错误");

    /// <summary>处理一条 LOGIN，返回应答帧（调用方负责发送与身份绑定）。</summary>
    /// <param name="boundUserId">本连接已绑定的 userId；非空说明重复登录，回 1003。</param>
    public static async Task<IMessage> HandleAsync(
        IUserStore store,
        TokenIssuer issuer,
        Login message,
        string? boundUserId = null,
        CancellationToken cancellationToken = default)
    {
        // 防御性：正常客户端一条连接只登一次。不断开——解耦校验与连接寿命，
        // 客户端收到 1003 后自行决定重新走干净流程。
        if (boundUserId is not null)
        {
            return new LoginErr(ErrorCodes.InvalidToken, "连接已登录");
        }

        // 编号在库里是大写；用户手抄常写成小写，比较前统一归一化，
        // 否则"编号没错却登不进去"会变成最难排查的一类问题。
        var username = AccountNumber.Normalize(message.Username);
        var user = await store.FindByUsernameAsync(username, cancellationToken).ConfigureAwait(false);

        // 时序对齐：没有用户就对着一次性生成的 dummy 串算同样的 PBKDF2，
        // 两条路径的算力开销一致，响应时间不再泄露「用户是否存在」。
        var storedHash = user?.PasswordHash ?? DummyStoredHash.Value;

        bool verified;
        try
        {
            verified = PasswordHasher.Verify(message.PasswordHash, storedHash);
        }
        catch (PasswordHashFormatException ex)
        {
            // 只有落库串损坏才会走到这：数据完整性故障记日志，但对端只看到普通的密码错。
            Console.Error.WriteLine($"[cheers] 落库哈希损坏（user={message.Username}）：{ex.Message}");
            verified = false;
        }

        // user is null 时 verified 必为 false（dummy 的原连本地都不知道），双保险防呆。
        if (user is null || !verified)
        {
            return BadCredentials();
        }

        await store.TouchLastLoginAsync(user.Username, DateTime.UtcNow, cancellationToken).ConfigureAwait(false);
        // username 一并回显：编号只在注册时下发过一次，不回显用户就再也看不到自己的号。
        return new LoginOk(
            user.UserId,
            issuer.Issue(user.UserId),
            user.Nickname,
            user.Avatar,
            user.Signature,
            user.Username);
    }

    /// <summary>
    /// 首次用到时才生成一条合法格式的落库串（一次 PBKDF2，约 10ms，进程内只算一次）。
    /// 它的原连（能通过 Verify 的输入）不存在于任何地方——对它验证永远失败，仅用于耗时对齐。
    /// </summary>
    private static readonly Lazy<string> DummyStoredHash = new(
        () => PasswordHasher.SecondHash("pbkdf2$10000$AAAAAAAAAAAAAAAAAAAAAA==$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
        LazyThreadSafetyMode.ExecutionAndPublication);
}
