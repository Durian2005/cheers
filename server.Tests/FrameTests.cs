using System.Text;
using Peerline.Server.Net;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 帧编解码的边界行为：粘包、半包、超长、错版本、长度不一致。
/// </summary>
/// <remarks>
/// 这些用例与 Rust 侧 <c>frame.rs</c> 的测试一一对应。两侧跑同一组场景，
/// 才能保证「客户端写出来的帧，服务端一定能按同样规则读回去」。
/// </remarks>
public sealed class FrameTests
{
    [Fact]
    public async Task RoundTrip()
    {
        var body = Encoding.UTF8.GetBytes("""{"msgId":"m1"}""");
        var header = FrameHeader.Create(MessageType.Text, (uint)body.Length);

        await using var stream = new MemoryStream();
        await FrameWriter.WriteAsync(stream, header, body);
        stream.Position = 0;

        var (readHeader, readBody) = await FrameReader.ReadAsync(stream);

        Assert.Equal(header, readHeader);
        Assert.Equal(body, readBody);
    }

    [Fact]
    public async Task StickyTwoFrames()
    {
        var first = Encoding.UTF8.GetBytes("{}");
        var second = Encoding.UTF8.GetBytes("abc");
        var firstHeader = FrameHeader.Create(MessageType.Ping, (uint)first.Length);
        var secondHeader = FrameHeader.Create(MessageType.Text, (uint)second.Length);

        await using var stream = new MemoryStream();
        await FrameWriter.WriteAsync(stream, firstHeader, first);
        await FrameWriter.WriteAsync(stream, secondHeader, second);
        stream.Position = 0;

        var one = await FrameReader.ReadAsync(stream);
        var two = await FrameReader.ReadAsync(stream);

        Assert.Equal(firstHeader, one.Header);
        Assert.Equal(first, one.Body);
        Assert.Equal(secondHeader, two.Header);
        Assert.Equal(second, two.Body);
    }

    /// <summary>一次只吐出 1 字节的流，强制 ReadExactly 多次读取才算读满。</summary>
    [Fact]
    public async Task SplitFrameAcrossReads()
    {
        var body = Enumerable.Repeat((byte)7, 100).ToArray();
        var header = FrameHeader.Create(MessageType.Text, (uint)body.Length);

        var bytes = header.Encode().Concat(body).ToArray();
        await using var stream = new DripStream(bytes);

        var (readHeader, readBody) = await FrameReader.ReadAsync(stream);

        Assert.Equal(header, readHeader);
        Assert.Equal(body, readBody);
    }

    /// <summary>超长帧必须在分配负载内存之前被拒，否则一个 4GB 的声明就是内存耗尽入口。</summary>
    [Fact]
    public async Task OversizedBodyRejectedBeforeAllocation()
    {
        var header = FrameHeader.Create(MessageType.Text, FrameHeader.MaxBodyLength + 1);
        await using var stream = new MemoryStream(header.Encode(), writable: false);

        var error = await Assert.ThrowsAsync<ProtocolException>(async () =>
            await FrameReader.ReadAsync(stream));

        Assert.Contains("超限", error.Message);
    }

    [Fact]
    public async Task WrongVersionRejected()
    {
        var bytes = FrameHeader.Create(MessageType.Ping, 2).Encode();
        bytes[4] = 2;

        await using var stream = new MemoryStream(bytes, writable: false);

        var error = await Assert.ThrowsAsync<ProtocolException>(async () =>
            await FrameReader.ReadAsync(stream));

        Assert.Contains("版本", error.Message);
    }

    [Fact]
    public async Task EmptyBodyAllowed()
    {
        await using var stream = new MemoryStream();
        await FrameWriter.WriteAsync(stream, FrameHeader.Create(MessageType.Ping, 0), ReadOnlyMemory<byte>.Empty);
        stream.Position = 0;

        var (header, body) = await FrameReader.ReadAsync(stream);

        Assert.Equal(MessageType.Ping, header.Type);
        Assert.Empty(body);
    }

    /// <summary>头里写 10 字节、实际给 3 字节，是调用方 bug，必须报错而不是照发。</summary>
    [Fact]
    public async Task WriteRejectsLengthMismatch()
    {
        await using var stream = new MemoryStream();

        await Assert.ThrowsAsync<ProtocolException>(async () =>
            await FrameWriter.WriteAsync(stream, FrameHeader.Create(MessageType.Text, 10), new byte[3]));
    }

    /// <summary>帧头布局必须严格是大端：长度 0x00010203 要写成 00 01 02 03。</summary>
    [Fact]
    public void HeaderIsBigEndianOnWire()
    {
        var header = new FrameHeader(0x00010203, FrameHeader.CurrentVersion, MessageType.Ack, 0x0506);
        var bytes = header.Encode();

        Assert.Equal(new byte[] { 0x00, 0x01, 0x02, 0x03, 0x01, 22, 0x05, 0x06 }, bytes);
        Assert.Equal(header, FrameHeader.Decode(bytes));
    }

    /// <summary>读到一半对端断开，应抛 EndOfStreamException，而不是返回半截帧。</summary>
    [Fact]
    public async Task TruncatedBodyThrowsEndOfStream()
    {
        var header = FrameHeader.Create(MessageType.Text, 10);
        await using var stream = new MemoryStream(header.Encode().Concat(new byte[3]).ToArray(), writable: false);

        await Assert.ThrowsAsync<EndOfStreamException>(async () => await FrameReader.ReadAsync(stream));
    }

    /// <summary>每次最多返回 1 字节的只读流，用来复现半包。</summary>
    private sealed class DripStream : Stream
    {
        private readonly byte[] _data;
        private int _position;

        public DripStream(byte[] data) => _data = data;

        public override bool CanRead => true;
        public override bool CanSeek => false;
        public override bool CanWrite => false;
        public override long Length => _data.Length;

        public override long Position
        {
            get => _position;
            set => throw new NotSupportedException();
        }

        public override int Read(Span<byte> buffer)
        {
            if (_position >= _data.Length || buffer.IsEmpty)
            {
                return 0;
            }

            buffer[0] = _data[_position++];
            return 1;
        }

        public override ValueTask<int> ReadAsync(Memory<byte> buffer, CancellationToken cancellationToken = default)
            => ValueTask.FromResult(Read(buffer.Span));

        public override int Read(byte[] buffer, int offset, int count)
            => Read(buffer.AsSpan(offset, count));

        public override void Flush()
        {
        }

        public override long Seek(long offset, SeekOrigin origin) => throw new NotSupportedException();

        public override void SetLength(long value) => throw new NotSupportedException();

        public override void Write(byte[] buffer, int offset, int count) => throw new NotSupportedException();
    }
}
