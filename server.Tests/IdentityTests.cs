using System.Net;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 本机身份：生成、幂等、损坏时明确报错、证书形状与指纹算法。
/// </summary>
/// <remarks>
/// 与 Rust 侧 <c>tests/identity.rs</c> 覆盖同一组场景；指纹必须能由 DER 独立算出来，
/// 否则两侧对不上时无法判断是谁写错了。
/// </remarks>
public sealed class IdentityTests
{
    [Fact]
    public void CreatesThenReloadsWithoutRegenerating()
    {
        var directory = NewTempDirectory();
        try
        {
            var first = Identity.LoadOrCreate(directory);

            Assert.True(File.Exists(first.CertificatePath));
            Assert.True(File.Exists(first.PrivateKeyPath));
            Assert.Matches("^[0-9a-f]{64}$", first.Fingerprint);

            var certificateBefore = File.ReadAllBytes(first.CertificatePath);
            var privateKeyBefore = File.ReadAllBytes(first.PrivateKeyPath);

            var second = Identity.LoadOrCreate(directory);

            Assert.Equal(first.Fingerprint, second.Fingerprint);
            Assert.Equal(certificateBefore, File.ReadAllBytes(second.CertificatePath));
            Assert.Equal(privateKeyBefore, File.ReadAllBytes(second.PrivateKeyPath));
        }
        finally
        {
            DeleteQuietly(directory);
        }
    }

    [Fact]
    public void DeletingDirectoryChangesFingerprint()
    {
        var directory = NewTempDirectory();
        try
        {
            var first = Identity.LoadOrCreate(directory);
            Directory.Delete(directory, recursive: true);

            var second = Identity.LoadOrCreate(directory);

            Assert.NotEqual(first.Fingerprint, second.Fingerprint);
        }
        finally
        {
            DeleteQuietly(directory);
        }
    }

    [Fact]
    public void PartialStateIsAnErrorNotASilentRegenerate()
    {
        var directory = NewTempDirectory();
        try
        {
            Identity.LoadOrCreate(directory);
            File.Delete(Path.Combine(directory, Identity.PrivateKeyFileName));

            Assert.Throws<IdentityException>(() => Identity.LoadOrCreate(directory));

            // 没有悄悄重建：证书还在，再次调用仍然报错。
            Assert.True(File.Exists(Path.Combine(directory, Identity.CertificateFileName)));
            Assert.Throws<IdentityException>(() => Identity.LoadOrCreate(directory));
        }
        finally
        {
            DeleteQuietly(directory);
        }
    }

    [Fact]
    public void CorruptCertificateIsReportedAndNotOverwritten()
    {
        var directory = NewTempDirectory();
        try
        {
            Identity.LoadOrCreate(directory);
            var certificatePath = Path.Combine(directory, Identity.CertificateFileName);
            File.WriteAllText(certificatePath, "not a pem");

            Assert.Throws<IdentityException>(() => Identity.LoadOrCreate(directory));

            Assert.Equal("not a pem", File.ReadAllText(certificatePath));
        }
        finally
        {
            DeleteQuietly(directory);
        }
    }

    [Fact]
    public void CertificateShapeMatchesProtocol()
    {
        var directory = NewTempDirectory();
        try
        {
            var identity = Identity.LoadOrCreate(directory);

            using var certificate = identity.LoadCertificateWithPrivateKey();
            Assert.True(certificate.HasPrivateKey);

            using var publicKey = certificate.GetECDsaPublicKey();
            Assert.NotNull(publicKey);
            Assert.Equal(256, publicKey.KeySize);

            var alternativeNames = Assert.Single(
                certificate.Extensions.OfType<X509SubjectAlternativeNameExtension>());
            Assert.Contains("localhost", alternativeNames.EnumerateDnsNames());
            Assert.Contains(IPAddress.Loopback, alternativeNames.EnumerateIPAddresses());

            var now = DateTime.Now;
            Assert.True(certificate.NotBefore < now, "证书应已生效");
            Assert.InRange(certificate.NotAfter, now.AddYears(9), now.AddYears(11));

            var expected = Convert.ToHexString(SHA256.HashData(certificate.RawData)).ToLowerInvariant();
            Assert.Equal(expected, identity.Fingerprint);
        }
        finally
        {
            DeleteQuietly(directory);
        }
    }

    private static string NewTempDirectory()
        => Path.Combine(Path.GetTempPath(), "peerline-identity-" + Guid.NewGuid().ToString("N"));

    private static void DeleteQuietly(string directory)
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
