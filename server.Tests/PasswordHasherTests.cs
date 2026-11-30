using System.Security.Cryptography;
using Peerline.Server.Security;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 口令哈希格式与两段式校验。常量取自 scripts/init-db.js（2026-11-29 T1.0 重播种后的值）：
/// 这些测试是 C# 实现与建库常量之间的跨语言对拍——Node 生成、C# 复算，任何一侧漂移都会在这里红。
/// </summary>
public sealed class PasswordHasherTests
{
    // 演示账号 demo_a：STAGE1 是客户端应产出的整串（不落库），STORED 是服务端二次哈希后的落库值。
    private const string DemoStage1A = "pbkdf2$10000$X52Ck5RqWH+wMQYIrx/sxw==$BOvyliuAauNfFyRZfx7VPEnQoNjkLC0S0XZixm/Zwp8=";
    private const string DemoStoredA = "pbkdf2$10000$G20VFVoyXOOKNCOhH9lbqg==$LIb6v+DK7KGTnRqKLy5GP3L0iKUtyHsGA/rvotgo38s=";
    private const string DemoStage1B = "pbkdf2$10000$OVbVWwU0z1Lhiy7WhRb7Pg==$RKdliW6bY9m6/rcV+p8SCNM9ocXyyLYG2KsCSWSVxLM=";
    private const string DemoStoredB = "pbkdf2$10000$NtZDGWTFbHNfnzL+E1cNTA==$3qwqpTJSnvA4puMQ7yC99/RJd7TnL2ZpOYz/BojRTT0=";

    [Fact]
    public void Parse_解码演示串_三段齐全长度正确()
    {
        var parts = PasswordHasher.Parse(DemoStage1A);

        Assert.Equal(10_000, parts.Iterations);
        Assert.Equal(16, parts.Salt.Length);
        Assert.Equal(32, parts.Hash.Length);
    }

    [Theory]
    [InlineData("pbkdf2$10000$AAAAAA==")]                                  // 段数不够
    [InlineData("pbkdf2$9999$X52Ck5RqWH+wMQYIrx/sxw==$BOvyliuAauNfFyRZfx7VPEnQoNjkLC0S0XZixm/Zwp8=")] // 迭代低于下限
    [InlineData("pbkdf2$10000$不是base64!$BOvyliuAauNfFyRZfx7VPEnQoNjkLC0S0XZixm/Zwp8=")]             // 盐解不开
    [InlineData("pbkdf2$10000$X52Ck5RqWH+wMQYIrx/sxw==$AAAAAAAAAAAAAAAAAAAAAA==")]                    // hash 16 字节
    [InlineData("md5$10000$X52Ck5RqWH+wMQYIrx/sxw==$BOvyliuAauNfFyRZfx7VPEnQoNjkLC0S0XZixm/Zwp8=")]   // 算法前缀不对
    public void Parse_畸形串一律拒绝(string value)
    {
        Assert.Throws<PasswordHashFormatException>(() => PasswordHasher.Parse(value));
    }

    /// <summary>
    /// 跨语言对拍的核心用例：C# 对 Node 生成的 stage1 重算二次哈希，必须命中 Node 落库的常量。
    /// 两套 PBKDF2 实现参数（迭代/盐/派生长度/编码）有任何漂移，这条会最先红。
    /// </summary>
    [Theory]
    [InlineData(DemoStage1A, DemoStoredA)]
    [InlineData(DemoStage1B, DemoStoredB)]
    public void Verify_演示常量链_CSharp复算命中Node落库值(string stage1, string stored)
    {
        Assert.True(PasswordHasher.Verify(stage1, stored));
    }

    [Fact]
    public void Verify_错口令派生的串_拒绝()
    {
        // 与 demo_a 同一账号、口令只差一个字符：派生串完全不同，必须拒绝。
        var wrongStage1 = DeriveStage1("demo_a", "Demo#2027");
        Assert.NotEqual(DemoStage1A, wrongStage1);
        Assert.False(PasswordHasher.Verify(wrongStage1, DemoStoredA));
    }

    [Fact]
    public void Verify_落库哈希被篡改一位_拒绝()
    {
        // 必须改哈希段【第一个】字符：它全部比特都参与解码。
        // base64 末尾字符的部分比特会被 padding 丢弃（s→t 解出的字节完全相同），
        // 改那里是无效篡改，这条用例自己会假阴性。
        var parts = DemoStoredA.Split('$');
        parts[3] = (parts[3][0] == 'L' ? "M" : "L") + parts[3][1..];
        var tampered = string.Join('$', parts);

        Assert.NotEqual(DemoStoredA, tampered);
        Assert.False(PasswordHasher.Verify(DemoStage1A, tampered));
    }

    [Fact]
    public void Verify_收到的串是垃圾_返回False而不是抛异常()
    {
        // 垃圾输入是常态不是故障：直连 TCP 的攻击者可以发任何字节。
        Assert.False(PasswordHasher.Verify("garbage", DemoStoredA));
    }

    [Fact]
    public void Verify_落库串损坏_抛异常()
    {
        // 落库串坏了是服务端数据完整性问题，静默 false 会把故障伪装成「密码错误」。
        Assert.Throws<PasswordHashFormatException>(
            () => PasswordHasher.Verify(DemoStage1A, "not-a-hash"));
    }

    [Fact]
    public void SecondHash_每次盐不同但都能验证通过()
    {
        var first = PasswordHasher.SecondHash(DemoStage1A);
        var second = PasswordHasher.SecondHash(DemoStage1A);

        Assert.NotEqual(first, second); // 服务端盐是随机的，两次落库值不同是正确行为
        Assert.True(PasswordHasher.Verify(DemoStage1A, first));
        Assert.True(PasswordHasher.Verify(DemoStage1A, second));

        // 迭代次数沿用客户端声明值，落库格式忠实反映实际参数。
        Assert.Equal(10_000, PasswordHasher.Parse(first).Iterations);
    }

    [Fact]
    public void SecondHash_拒绝迭代数不达标的串()
    {
        var weak = "pbkdf2$1000$X52Ck5RqWH+wMQYIrx/sxw==$BOvyliuAauNfFyRZfx7VPEnQoNjkLC0S0XZixm/Zwp8=";
        Assert.Throws<PasswordHashFormatException>(() => PasswordHasher.SecondHash(weak));
    }

    /// <summary>
    /// 用 C# 从零复算整条派生链（SHA-256 确定性盐 + PBKDF2），与 init-db.js 的常量逐字符对拍。
    /// 这条验证的是 T1.0 定下的确定性盐方案本身，而不只是二次哈希环节。
    /// </summary>
    [Fact]
    public void 客户端派生链_CSharp独立复算与建库常量一致()
    {
        Assert.Equal(DemoStage1A, DeriveStage1("demo_a", "Demo#2026"));
        Assert.Equal(DemoStage1B, DeriveStage1("demo_b", "Demo#2026"));
    }

    /// <summary>复现客户端派生算法（data-model §5 第 1 条）：盐 = SHA-256("peerline:" + username) 前 16 字节。注册集成测试也复用它。</summary>
    internal static string DeriveStage1(string username, string password)
    {
        var prefix = "peerline:"u8.ToArray();
        var name = System.Text.Encoding.UTF8.GetBytes(username);
        var salt = SHA256.HashData(prefix.Concat(name).ToArray())[..16];
        var hash = Rfc2898DeriveBytes.Pbkdf2(password, salt, 10_000, HashAlgorithmName.SHA256, 32);
        return PasswordHasher.Format(10_000, salt, hash);
    }
}
