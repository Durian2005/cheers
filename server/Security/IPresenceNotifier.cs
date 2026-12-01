namespace Peerline.Server.Security;

/// <summary>
/// 在线状态广播出口：某人上线/下线时，把变化告诉需要知道的人。
/// </summary>
/// <remarks>
/// 为什么现在就要抽出这个接口：T2.1 引入「断开即下线」时还没有好友关系查询（T2.5 才做），
/// 直接写死成空实现又会让 T2.5 变成「回头改 Session 的 finally」——
/// 那是最容易漏、最容易引入回归的一类改动。这里先把调用点固定下来，
/// T2.5 只替换实现，<see cref="Session"/> 一行不动。
///
/// <para>
/// 实现方必须自己承担「查谁需要知道」的成本，且**不得**让异常冒到会话循环里：
/// 一个用户下线不该把别人的会话弄挂。
/// </para>
/// </remarks>
internal interface IPresenceNotifier
{
    /// <summary>通知某人上下线。</summary>
    /// <param name="userId">状态变化的人。</param>
    /// <param name="online"><c>true</c> 上线，<c>false</c> 下线。</param>
    /// <param name="cancellationToken">取消令牌。</param>
    ValueTask NotifyAsync(string userId, bool online, CancellationToken cancellationToken);
}

/// <summary>
/// 空实现：T2.1 阶段没有好友关系可查，先让调用点跑通。
/// </summary>
/// <remarks>
/// 保留而不是「T2.1 先不调用」：调用点一旦留到后面补，就要回头改会话生命周期的 finally 块，
/// 而那里正是最难测的地方。
/// </remarks>
internal sealed class NullPresenceNotifier : IPresenceNotifier
{
    /// <summary>共享实例；无状态。</summary>
    public static readonly NullPresenceNotifier Instance = new();

    /// <inheritdoc/>
    public ValueTask NotifyAsync(string userId, bool online, CancellationToken cancellationToken)
        => ValueTask.CompletedTask;
}
