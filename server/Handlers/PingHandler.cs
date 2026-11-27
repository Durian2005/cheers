using Peerline.Server.Protocol;

namespace Peerline.Server.Handlers;

/// <summary>心跳处理：回一帧 <c>PONG(19)</c>。</summary>
/// <remarks>
/// 控制通道 90 秒无任何帧时由客户端发 PING，两次没有 PONG 判掉线（协议 §2.3）。
/// 服务端只需原样应答，不记录、不做超时统计 —— 那是会话层的事。
/// </remarks>
internal static class PingHandler
{
    public static ValueTask HandleAsync(Session session, CancellationToken cancellationToken)
        => session.SendAsync(new Pong(), cancellationToken);
}
