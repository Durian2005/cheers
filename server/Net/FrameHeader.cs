using System.Buffers.Binary;
using Peerline.Server.Protocol;

namespace Peerline.Server.Net;

/// <summary>
/// 8 字节定长帧头，全大端序：<c>body_len:u32 | ver:u8 | type:u8 | flags:u16</c>。
/// </summary>
/// <remarks>
/// 版本与长度校验放在 <see cref="Decode"/> / <see cref="Validate"/> 内部，而不是交给调用方：
/// 任何一个读取方漏检，超长长度就会变成按声明值分配内存的入口（<c>docs/protocol.md</c> §2）。
/// </remarks>
/// <param name="BodyLength">负载字节数，不含头本身。</param>
/// <param name="Version">协议版本，当前为 1。</param>
/// <param name="Type">消息类型。</param>
/// <param name="Flags">预留标志位，当前恒为 0。</param>
public readonly record struct FrameHeader(uint BodyLength, byte Version, MessageType Type, ushort Flags)
{
    /// <summary>帧头固定长度。</summary>
    public const int Size = 8;

    /// <summary>当前协议版本，与 Rust 侧 <c>PROTOCOL_VERSION</c> 保持一致。</summary>
    public const byte CurrentVersion = 1;

    /// <summary>单帧负载上限 8 MiB，与 Rust 侧 <c>MAX_BODY</c> 保持一致。</summary>
    public const uint MaxBodyLength = 8 * 1024 * 1024;

    /// <summary>构造一个当前版本、无标志位的帧头。</summary>
    public static FrameHeader Create(MessageType type, uint bodyLength)
        => new(bodyLength, CurrentVersion, type, 0);

    /// <summary>把帧头写入 <paramref name="destination"/> 的前 8 字节。</summary>
    /// <exception cref="ArgumentException">目标缓冲区不足 8 字节。</exception>
    public void Encode(Span<byte> destination)
    {
        if (destination.Length < Size)
        {
            throw new ArgumentException($"帧头需要 {Size} 字节，实际 {destination.Length}", nameof(destination));
        }

        BinaryPrimitives.WriteUInt32BigEndian(destination, BodyLength);
        destination[4] = Version;
        destination[5] = (byte)Type;
        BinaryPrimitives.WriteUInt16BigEndian(destination[(Size - 2)..], Flags);
    }

    /// <summary>序列化为 8 字节。</summary>
    public byte[] Encode()
    {
        var buffer = new byte[Size];
        Encode(buffer);
        return buffer;
    }

    /// <summary>从 8 字节反序列化，并校验版本与长度上限。</summary>
    /// <exception cref="ProtocolException">长度不足、版本不匹配或负载超限。</exception>
    public static FrameHeader Decode(ReadOnlySpan<byte> buffer)
    {
        if (buffer.Length < Size)
        {
            throw new ProtocolException($"帧头需要 {Size} 字节，实际 {buffer.Length}");
        }

        var header = new FrameHeader(
            BinaryPrimitives.ReadUInt32BigEndian(buffer),
            buffer[4],
            (MessageType)buffer[5],
            BinaryPrimitives.ReadUInt16BigEndian(buffer[(Size - 2)..]));

        header.Validate();
        return header;
    }

    /// <summary>校验版本与负载长度。自造帧头时也应调用。</summary>
    /// <exception cref="ProtocolException">版本不匹配或负载超限。</exception>
    public void Validate()
    {
        if (Version != CurrentVersion)
        {
            throw new ProtocolException($"协议版本不匹配：期望 {CurrentVersion}，实际 {Version}");
        }

        if (BodyLength > MaxBodyLength)
        {
            throw new ProtocolException($"帧负载超限：{BodyLength} > {MaxBodyLength}");
        }
    }
}
