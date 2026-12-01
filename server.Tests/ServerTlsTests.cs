using System.Net;
using System.Security.Authentication;
using Peerline.Server.Net;
using Peerline.Server.Protocol;
using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 服务端 TLS 端到端：真实回环端口 + 真实 TLS 握手 + 真实帧往返。
/// </summary>
/// <remarks>
/// 不只测帧编解码：握手、会话读循环、写队列串行化、PING→PONG 分发都在这一条路径上。
/// 服务端起在端口 0，由系统分配，避免测试之间抢端口。
/// </remarks>
public sealed class ServerTlsTests
{
    [Fact]
    public async Task PingOverTlsGetsPong()
    {
        var directory = TlsTestClient.NewTempDirectory();
        try
        {
            var identity = Identity.LoadOrCreate(directory);
            await using var server = new TlsServer(IPAddress.Loopback, 0, identity.LoadCertificateWithPrivateKey(), new FakeUserStore(), new FakeFriendStore(), new TokenIssuer());
            server.Start();

            using var cts = new CancellationTokenSource(TimeSpan.FromSeconds(10));
            var run = server.RunAsync(cts.Token);

            await using var ssl = await TlsTestClient.ConnectAsync(server.Port, identity.Fingerprint, cts.Token);

            var body = MessageCodec.Encode(new Ping());
            await FrameWriter.WriteAsync(
                ssl,
                FrameHeader.Create(MessageType.Ping, (uint)body.Length),
                body,
                cts.Token);

            var (header, responseBody) = await FrameReader.ReadAsync(ssl, cts.Token);

            Assert.Equal(MessageType.Pong, header.Type);
            Assert.IsType<Pong>(MessageCodec.Decode(header.Type, responseBody));

            cts.Cancel();
            await run;
        }
        finally
        {
            TlsTestClient.DeleteQuietly(directory);
        }
    }

    /// <summary>协议 §2.1：body_len = 0 的纯信号帧等价于 {}，服务端也应回 PONG。</summary>
    [Fact]
    public async Task EmptyBodyPingIsAccepted()
    {
        var directory = TlsTestClient.NewTempDirectory();
        try
        {
            var identity = Identity.LoadOrCreate(directory);
            await using var server = new TlsServer(IPAddress.Loopback, 0, identity.LoadCertificateWithPrivateKey(), new FakeUserStore(), new FakeFriendStore(), new TokenIssuer());
            server.Start();

            using var cts = new CancellationTokenSource(TimeSpan.FromSeconds(10));
            var run = server.RunAsync(cts.Token);

            await using var ssl = await TlsTestClient.ConnectAsync(server.Port, identity.Fingerprint, cts.Token);

            await FrameWriter.WriteAsync(
                ssl,
                FrameHeader.Create(MessageType.Ping, 0),
                ReadOnlyMemory<byte>.Empty,
                cts.Token);

            var (header, responseBody) = await FrameReader.ReadAsync(ssl, cts.Token);

            Assert.Equal(MessageType.Pong, header.Type);
            Assert.IsType<Pong>(MessageCodec.Decode(header.Type, responseBody));

            cts.Cancel();
            await run;
        }
        finally
        {
            TlsTestClient.DeleteQuietly(directory);
        }
    }

    /// <summary>客户端指纹不符时握手失败，但服务端必须继续 accept，而不是退出。</summary>
    [Fact]
    public async Task WrongFingerprintIsRejectedWithoutKillingServer()
    {
        var directory = TlsTestClient.NewTempDirectory();
        try
        {
            var identity = Identity.LoadOrCreate(directory);
            await using var server = new TlsServer(IPAddress.Loopback, 0, identity.LoadCertificateWithPrivateKey(), new FakeUserStore(), new FakeFriendStore(), new TokenIssuer());
            server.Start();

            using var cts = new CancellationTokenSource(TimeSpan.FromSeconds(10));
            var run = server.RunAsync(cts.Token);

            await Assert.ThrowsAsync<AuthenticationException>(
                () => TlsTestClient.ConnectAsync(server.Port, TlsTestClient.FlipLastHex(identity.Fingerprint), cts.Token));

            // 失败的握手不应该影响监听：换正确指纹仍然能拿到 PONG。
            await using var ssl = await TlsTestClient.ConnectAsync(server.Port, identity.Fingerprint, cts.Token);

            var body = MessageCodec.Encode(new Ping());
            await FrameWriter.WriteAsync(
                ssl,
                FrameHeader.Create(MessageType.Ping, (uint)body.Length),
                body,
                cts.Token);

            var (header, responseBody) = await FrameReader.ReadAsync(ssl, cts.Token);
            Assert.Equal(MessageType.Pong, header.Type);
            Assert.IsType<Pong>(MessageCodec.Decode(header.Type, responseBody));

            cts.Cancel();
            await run;
        }
        finally
        {
            TlsTestClient.DeleteQuietly(directory);
        }
    }

    /// <summary>协议 §2.3：畸形 JSON 只丢这一帧，连接必须保留，后续消息仍能处理。</summary>
    [Fact]
    public async Task MalformedFrameIsDroppedAndConnectionSurvives()
    {
        var directory = TlsTestClient.NewTempDirectory();
        try
        {
            var identity = Identity.LoadOrCreate(directory);
            await using var server = new TlsServer(IPAddress.Loopback, 0, identity.LoadCertificateWithPrivateKey(), new FakeUserStore(), new FakeFriendStore(), new TokenIssuer());
            server.Start();

            using var cts = new CancellationTokenSource(TimeSpan.FromSeconds(10));
            var run = server.RunAsync(cts.Token);

            await using var ssl = await TlsTestClient.ConnectAsync(server.Port, identity.Fingerprint, cts.Token);

            // type=1（LOGIN）配一个不完整的 JSON：解码失败，但连接要活下来。
            var malformed = "{"u8.ToArray();
            await FrameWriter.WriteAsync(
                ssl,
                FrameHeader.Create(MessageType.Login, (uint)malformed.Length),
                malformed,
                cts.Token);

            var body = MessageCodec.Encode(new Ping());
            await FrameWriter.WriteAsync(
                ssl,
                FrameHeader.Create(MessageType.Ping, (uint)body.Length),
                body,
                cts.Token);

            var (header, responseBody) = await FrameReader.ReadAsync(ssl, cts.Token);
            Assert.Equal(MessageType.Pong, header.Type);
            Assert.IsType<Pong>(MessageCodec.Decode(header.Type, responseBody));

            cts.Cancel();
            await run;
        }
        finally
        {
            TlsTestClient.DeleteQuietly(directory);
        }
    }
}
