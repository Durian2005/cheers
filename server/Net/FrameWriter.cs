using Peerline.Server.Protocol;

namespace Peerline.Server.Net;

/// <summary>
/// 把一个完整帧写进字节流：头与负载拼进同一缓冲区，一次写出。
/// </summary>
/// <remarks>
/// 不分两次写是为了避免「先发出半个头」导致对端卡在 <c>ReadExactly</c> 上等剩余字节，
/// 同时减少一次系统调用。调用方负责串行化同一连接的写操作（每会话一个写队列），
/// 否则两个 Task 并发写同一流仍会让帧交错。
/// </remarks>
public static class FrameWriter
{
    /// <summary>写出一个完整帧。</summary>
    /// <exception cref="ProtocolException">
    /// 帧头声明的长度与实际负载不一致（调用方 bug），或帧头本身非法（版本/超限）。
    /// </exception>
    public static async ValueTask WriteAsync(
        Stream stream,
        FrameHeader header,
        ReadOnlyMemory<byte> body,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(stream);

        if (header.BodyLength != body.Length)
        {
            throw new ProtocolException(
                $"帧头声明的长度 {header.BodyLength} 与实际负载长度 {body.Length} 不一致");
        }

        header.Validate();

        var buffer = new byte[FrameHeader.Size + body.Length];
        header.Encode(buffer);
        body.CopyTo(buffer.AsMemory(FrameHeader.Size));

        await stream.WriteAsync(buffer, cancellationToken).ConfigureAwait(false);
        await stream.FlushAsync(cancellationToken).ConfigureAwait(false);
    }
}
