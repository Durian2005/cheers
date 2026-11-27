using System.Net;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;

namespace Peerline.Server.Security;

/// <summary>
/// 服务端的本机身份：自签证书、私钥与指纹。
/// </summary>
/// <remarks>
/// 与 Rust 侧 <c>peerline-protocol::identity</c> 产出同一种格式：
/// <list type="bullet">
/// <item>证书 <c>cert.pem</c>、私钥 <c>key.pem</c>（PKCS#8），均为 PEM；</item>
/// <item>指纹 = DER 的 SHA-256，小写十六进制、无分隔符、64 字符。</item>
/// </list>
/// 指纹格式两侧必须逐字节一致，否则 TLS 校验永远对不上（<c>docs/protocol.md</c> §7）。
/// 私钥只存本机、不上传、不写日志。
/// </remarks>
public sealed class Identity
{
    /// <summary>证书文件名。</summary>
    public const string CertificateFileName = "cert.pem";

    /// <summary>私钥文件名（PKCS#8，未加密）。</summary>
    public const string PrivateKeyFileName = "key.pem";

    /// <summary>指纹固定长度（SHA-256 的 32 字节转 hex）。</summary>
    public const int FingerprintLength = 64;

    /// <summary>TLS 服务端用途的扩展密钥用法 OID（serverAuth）。</summary>
    private const string ServerAuthOid = "1.3.6.1.5.5.7.3.1";

    private Identity(string certificatePath, string privateKeyPath, string fingerprint)
    {
        CertificatePath = certificatePath;
        PrivateKeyPath = privateKeyPath;
        Fingerprint = fingerprint;
    }

    /// <summary>证书文件的绝对路径。</summary>
    public string CertificatePath { get; }

    /// <summary>私钥文件的绝对路径。</summary>
    public string PrivateKeyPath { get; }

    /// <summary>证书的 SHA-256 指纹（64 位小写 hex）。</summary>
    public string Fingerprint { get; }

    /// <summary>
    /// 服务端默认身份目录：<c>%LOCALAPPDATA%\PeerLineData\server\certs</c>。
    /// </summary>
    /// <remarks>不放安装目录 —— 卸载器会清空那一层，身份与数据会一起丢失。</remarks>
    public static string DefaultDirectory => Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
        "PeerLineData",
        "server",
        "certs");

    /// <summary>
    /// 从目录加载身份；没有身份时生成一份。幂等：文件存在就只读不写。
    /// </summary>
    /// <exception cref="IdentityException">只存在一个文件、或文件无法解析。</exception>
    public static Identity LoadOrCreate(string directory)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(directory);

        var certificatePath = Path.Combine(directory, CertificateFileName);
        var privateKeyPath = Path.Combine(directory, PrivateKeyFileName);
        var hasCertificate = File.Exists(certificatePath);
        var hasPrivateKey = File.Exists(privateKeyPath);

        if (!hasCertificate && !hasPrivateKey)
        {
            Directory.CreateDirectory(directory);
            CreateFiles(certificatePath, privateKeyPath);
        }
        else if (hasCertificate != hasPrivateKey)
        {
            throw new IdentityException(
                $"身份文件不完整：{certificatePath} 与 {privateKeyPath} 必须同时存在。删除 {directory} 可重置身份。");
        }

        return Load(certificatePath, privateKeyPath);
    }

    /// <summary>
    /// 读出一份带私钥的证书，供 <c>SslStream.AuthenticateAsServerAsync</c> 使用。
    /// </summary>
    /// <remarks>
    /// Windows 的 Schannel **不支持临时私钥**：直接 <c>CreateFromPemFile</c> 得到的证书带 ephemeral key，
    /// 握手时会报 "The platform does not support ephemeral keys"（实测 .NET 9 / Windows）。
    /// 因此先内存导出 PKCS#12，再以 <see cref="X509KeyStorageFlags.UserKeySet"/> 导入，
    /// 让私钥落到用户密钥容器的**临时项**；不设 <c>PersistKeySet</c>，
    /// 证书 Dispose 时容器随之删除（实测不会随重启堆积）。
    /// </remarks>
    /// <exception cref="IdentityException">文件无法解析，或导入后仍没有私钥。</exception>
    public X509Certificate2 LoadCertificateWithPrivateKey()
    {
        try
        {
            using var pemCertificate = X509Certificate2.CreateFromPemFile(CertificatePath, PrivateKeyPath);
            if (!pemCertificate.HasPrivateKey)
            {
                throw new IdentityException($"证书 {CertificatePath} 没有可用的私钥。");
            }

            var pkcs12 = pemCertificate.Export(X509ContentType.Pkcs12);
            var certificate = X509CertificateLoader.LoadPkcs12(
                pkcs12,
                password: null,
                X509KeyStorageFlags.UserKeySet);

            if (!certificate.HasPrivateKey)
            {
                certificate.Dispose();
                throw new IdentityException($"证书 {CertificatePath} 导入后没有可用的私钥。");
            }

            return certificate;
        }
        catch (CryptographicException ex)
        {
            throw new IdentityException(
                $"身份文件损坏：{ex.Message}。删除 {Path.GetDirectoryName(CertificatePath)} 可重置身份。",
                ex);
        }
    }

    private static Identity Load(string certificatePath, string privateKeyPath)
    {
        try
        {
            // 一次把证书与私钥都读出来：既算指纹，也顺带验证两者确实配对。
            //
            // 不要拆成「先 CreateFromPemFile(cert) 算指纹、再 CreateFromPemFile(cert, key)」：
            // 在 Windows 上先加载的仅证书实例未释放时，第二次加载会被误判为
            // “key does not match the certificate”（实测 .NET 9）。
            using var certificate = X509Certificate2.CreateFromPemFile(certificatePath, privateKeyPath);

            if (!certificate.HasPrivateKey)
            {
                throw new IdentityException($"私钥文件 {privateKeyPath} 没有可用的私钥。");
            }

            var fingerprint = certificate.GetCertHashString(HashAlgorithmName.SHA256).ToLowerInvariant();
            if (fingerprint.Length != FingerprintLength)
            {
                throw new IdentityException(
                    $"指纹长度异常（{fingerprint.Length}），期望 {FingerprintLength} 位小写 hex。");
            }

            return new Identity(certificatePath, privateKeyPath, fingerprint);
        }
        catch (CryptographicException ex)
        {
            throw new IdentityException(
                $"身份文件损坏：{ex.Message}。删除 {Path.GetDirectoryName(certificatePath)} 可重置身份。",
                ex);
        }
    }

    private static void CreateFiles(string certificatePath, string privateKeyPath)
    {
        // ECDSA P-256：与 Rust 侧 rcgen 的 PKCS_ECDSA_P256_SHA256 对应。
        using var key = ECDsa.Create(ECCurve.NamedCurves.nistP256);

        var request = new CertificateRequest("CN=PeerLine", key, HashAlgorithmName.SHA256);

        var alternativeNames = new SubjectAlternativeNameBuilder();
        alternativeNames.AddDnsName("localhost");
        alternativeNames.AddIpAddress(IPAddress.Loopback);
        var primaryAddress = TryGetPrimaryIPv4();
        if (primaryAddress is not null && !primaryAddress.Equals(IPAddress.Loopback))
        {
            // 局域网演示时对端用 IP 连过来，证书里没有这个 IP 就校验不过。
            alternativeNames.AddIpAddress(primaryAddress);
        }

        request.CertificateExtensions.Add(alternativeNames.Build());
        request.CertificateExtensions.Add(new X509BasicConstraintsExtension(false, false, 0, critical: true));
        request.CertificateExtensions.Add(new X509KeyUsageExtension(X509KeyUsageFlags.DigitalSignature, critical: true));
        request.CertificateExtensions.Add(
            new X509EnhancedKeyUsageExtension(new OidCollection { new Oid(ServerAuthOid) }, critical: false));

        // 有效期 10 年，提前一天生效以容忍两机时钟的小幅偏差。
        var now = DateTimeOffset.UtcNow;
        using var certificate = request.CreateSelfSigned(now.AddDays(-1), now.AddYears(10));

        // 先写私钥再写证书：中途失败会留下"只有私钥"的不完整状态，
        // 下次启动明确报错，而不是悄悄重建一对新的。
        File.WriteAllText(privateKeyPath, key.ExportPkcs8PrivateKeyPem());
        File.WriteAllText(certificatePath, certificate.ExportCertificatePem());
    }

    /// <summary>
    /// 尽力取本机首个非回环 IPv4：UDP <c>Connect</c> 不发包，只让内核按路由表选出口地址。
    /// 取不到就返回 <c>null</c>，证书里只保留 localhost 与 127.0.0.1。
    /// </summary>
    private static IPAddress? TryGetPrimaryIPv4()
    {
        try
        {
            using var socket = new Socket(AddressFamily.InterNetwork, SocketType.Dgram, ProtocolType.Udp);
            socket.Connect(new IPEndPoint(IPAddress.Parse("8.8.8.8"), 80));
            return (socket.LocalEndPoint as IPEndPoint)?.Address;
        }
        catch (SocketException)
        {
            return null;
        }
    }
}
