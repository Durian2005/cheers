using Peerline.Server.Db;
using Peerline.Server.Protocol;
using Peerline.Server.Security;

namespace Peerline.Server.Handlers;

/// <summary>
/// 注册处理：<c>REGISTER(4)</c> → <c>REGISTER_RESULT(5)</c>。
/// </summary>
/// <remarks>
/// 校验顺序固定为「格式 → 唯一性」（M1.md T1.2）：格式非法的请求绝不去碰库——
/// 垃圾输入连查询的资格都没有，也省掉一次无谓往返。
/// 唯一性先查询给友好提示，但**最后一道防线是唯一索引不是查询**：并发注册同一个号时
/// 两个请求都能通过查询，只有索引能保证只成功一个，撞 <c>E11000</c> 同样回 1002。
/// 本类只做判定、不做 I/O（响应由 <see cref="Session"/> 发出）：返回值设计让单测
/// 不需要真实 socket 与写队列。
///
/// <para>
/// <c>username</c> 是**服务端分配的编号**（`U-2026-0001`），客户端必须先取号
/// （`ALLOC_ACCOUNT(72)`）才能发本帧——因为 stage1 的盐由用户名派生。
/// 自选用户名一律按格式非法拒绝：编号的语义是"按编号加好友"的唯一寻址方式，
/// 放进任意字符串就等于把编号体系架空。
/// </para>
/// </remarks>
internal static class RegisterHandler
{
    /// <summary>处理一条 REGISTER，返回应答帧（调用方负责发送）。</summary>
    public static async Task<RegisterResult> HandleAsync(
        IUserStore store, Register message, CancellationToken cancellationToken = default)
    {
        // nickname 收尾去空格：客户端输入框难免带出首尾空白，按 trim 后口径校验与落库。
        // username 归一化（去空白 + 大写）后再校验与落库：用户手抄的编号常是小写。
        var username = AccountNumber.Normalize(message.Username);
        var nickname = message.Nickname.Trim();

        if (!AccountNumber.IsValid(username))
        {
            return Fail(ErrorCodes.InvalidInput, "账号编号格式非法（应为 U-年份-序号，由服务端分配）");
        }

        if (nickname.Length is < 1 or > 24)
        {
            return Fail(ErrorCodes.InvalidInput, "昵称长度非法（1–24 字符）");
        }

        try
        {
            _ = PasswordHasher.Parse(message.PasswordHash);
        }
        catch (PasswordHashFormatException)
        {
            return Fail(ErrorCodes.InvalidInput, "口令哈希格式非法");
        }

        // 友好路径：命中已存在直接回 1002，不发起插入。
        if (await store.FindByUsernameAsync(username, cancellationToken).ConfigureAwait(false) is not null)
        {
            return Fail(ErrorCodes.UsernameTaken, "编号已被占用");
        }

        var record = new UserRecord
        {
            Username = username,
            Nickname = nickname,
            // 落库的是二次哈希，不是客户端发来的 stage1 原串（data-model §5 第 2 条）。
            PasswordHash = PasswordHasher.SecondHash(message.PasswordHash),
            CreatedAt = DateTime.UtcNow,
        };

        try
        {
            await store.InsertAsync(record, cancellationToken).ConfigureAwait(false);
        }
        catch (UsernameTakenException)
        {
            // 并发注册同一个编号：查询通过了，插入撞唯一索引。响应与友好路径完全一致。
            return Fail(ErrorCodes.UsernameTaken, "编号已被占用");
        }

        return new RegisterResult(Ok: true);
    }

    private static RegisterResult Fail(ushort code, string message) => new(Ok: false, Code: code, Message: message);
}
