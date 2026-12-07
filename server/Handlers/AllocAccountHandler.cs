using Peerline.Server.Db;
using Peerline.Server.Protocol;

namespace Peerline.Server.Handlers;

/// <summary>
/// 账号编号分配：<c>ALLOC_ACCOUNT(72)</c> → <c>ALLOC_ACCOUNT_OK(73)</c>。
/// </summary>
/// <remarks>
/// 注册必须两步（protocol §3.3）：stage1 的盐是 <c>SHA-256("peerline:" + username)</c>
/// 的确定性派生，客户端得先知道编号才算得出 stage1。
///
/// <para>
/// 这里**只分配、不落库**：号码发给客户端后，昵称校验失败或用户直接关窗都会让这个号作废。
/// 宁可跳号也不做"预占 + 回滚"——那需要一份带着过期时间的预留表，而编号的唯一性
/// 只依赖唯一索引，跳号没有任何代价。
/// </para>
/// </remarks>
internal static class AllocAccountHandler
{
    /// <summary>分配一个编号。年份取服务端 UTC 时间，序号按年自增。</summary>
    /// <param name="nowUtc">当前 UTC 时间；显式传入而不是在方法里取，单测才能固定跨年行为。</param>
    public static async Task<AllocAccountOk> HandleAsync(
        IUserStore store,
        DateTime nowUtc,
        CancellationToken cancellationToken = default)
    {
        var year = nowUtc.Year;
        var sequence = await store.NextUserSequenceAsync(year, cancellationToken).ConfigureAwait(false);
        return new AllocAccountOk(AccountNumber.Format(year, sequence));
    }
}
