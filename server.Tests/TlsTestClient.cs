using System.Net;
using System.Net.Security;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using Peerline.Server.Net;
using Peerline.Server.Protocol;

namespace Peerline.Server.Tests;

/// <summary>
/// TLS 端到端测试的公共客户端工具：连回环端口、按指纹校验服务端证书、临时目录管理。
/// </summary>
/// <remarks>
/// 抽出来是因为「真实握手 + 真实帧」的用例不止一个文件（TLS 基础行为、会话鉴权守卫），
/// 各写一份 <c>ConnectAsync</c> 的话，指纹比对的判据一旦改动就会有文件漏掉。
/// 这里的比对口径与客户端 Rust 侧一致：DER 的 SHA-256、小写十六进制。
/// </remarks>
internal static class TlsTestClient
{
    /// <summary>连上回环端口并按指纹校验服务端证书；握手失败时自行清理连接。</summary>
    public static async Task<SslStream> ConnectAsync(
        int port,
        string expectedFingerprint,
        CancellationToken cancellationToken)
    {
        var client = new TcpClient();
        await client.ConnectAsync(IPAddress.Loopback, port, cancellationToken);

        var ssl = new SslStream(
            client.GetStream(),
            leaveInnerStreamOpen: false,
            userCertificateValidationCallback: (_, certificate, _, _) => Matches(certificate, expectedFingerprint));

        try
        {
            await ssl.AuthenticateAsClientAsync(
                new SslClientAuthenticationOptions { TargetHost = "localhost" },
                cancellationToken);

            return ssl;
        }
        catch
        {
            await ssl.DisposeAsync();
            client.Dispose();
            throw;
        }
    }

    /// <summary>证书指纹是否与期望值逐字节一致。</summary>
    public static bool Matches(X509Certificate? certificate, string expectedFingerprint)
    {
        if (certificate is null)
        {
            return false;
        }

        var actual = Convert.ToHexString(SHA256.HashData(certificate.GetRawCertData())).ToLowerInvariant();
        return string.Equals(actual, expectedFingerprint, StringComparison.Ordinal);
    }

    /// <summary>翻转指纹最后一位，用于构造「改一个字符就应被拒」的用例。</summary>
    public static string FlipLastHex(string fingerprint)
    {
        var last = fingerprint[^1];
        return fingerprint[..^1] + (last == '0' ? "1" : "0");
    }

    /// <summary>为本用例创建独立的临时身份目录，避免互相覆盖证书文件。</summary>
    public static string NewTempDirectory()
        => Path.Combine(Path.GetTempPath(), "peerline-server-tls-" + Guid.NewGuid().ToString("N"));

    /// <summary>把一条消息按协议帧格式写到流上。</summary>
    public static async Task SendAsync(Stream stream, IMessage message, CancellationToken cancellationToken)
    {
        var body = MessageCodec.Encode(message);
        await FrameWriter.WriteAsync(
            stream,
            FrameHeader.Create(message.Type, (uint)body.Length),
            body,
            cancellationToken);
    }

    /// <summary>读一个完整帧。</summary>
    public static Task<(FrameHeader Header, byte[] Body)> ReceiveAsync(
        Stream stream,
        CancellationToken cancellationToken)
        => FrameReader.ReadAsync(stream, cancellationToken).AsTask();

    /// <summary>清理临时目录；失败不影响断言结果。</summary>
    public static void DeleteQuietly(string directory)
    {
        try
        {
            if (Directory.Exists(directory))
            {
                Directory.Delete(directory, recursive: true);
            }
        }
        catch (IOException)
        {
            // 临时目录清理失败不影响断言结果。
        }
    }
}
