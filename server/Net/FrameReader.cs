using System.Net.Sockets;
using Peerline.Server.Protocol;

namespace Peerline.Server.Net;

/// <summary>
/// 从字节流读出一个完整帧：先读满 8 字节头，再按头里的长度读满负载。
/// </summary>
/// <remarks>
/// 用 <see cref="Stream.ReadExactlyAsync(Memory{byte}, CancellationToken)"/> 而不是 <c>ReadAsync</c>：
/// <c>ReadAsync</c> 返回「读到了多少」，半包时不会自己等齐，是粘包/半包 bug 的典型来源。
/// 参数是 <see cref="Stream"/> 而非 <see cref="NetworkStream"/>，因此同一份代码能跑在明文 TCP、
/// SslStream 和内存流（单测）上。
/// </remarks>
public static class FrameReader
{
    /// <summary>读取一个完整帧。</summary>
    /// <exception cref="EndOfStreamException">对端在帧读完之前关闭了连接。</exception>
    /// <exception cref="ProtocolException">版本不匹配或负载超限（在分配负载内存之前抛出）。</exception>
    public static async ValueTask<(FrameHeader Header, byte[] Body)> ReadAsync(
        Stream stream,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(stream);

        var head = new byte[FrameHeader.Size];
        await stream.ReadExactlyAsync(head, cancellationToken).ConfigureAwait(false);

        // Decode 内部已做版本与长度校验：非法帧不会被分配负载缓冲。
        var header = FrameHeader.Decode(head);

        var body = new byte[(int)header.BodyLength];
        if (body.Length > 0)
        {
            await stream.ReadExactlyAsync(body, cancellationToken).ConfigureAwait(false);
        }

        return (header, body);
    }
}
