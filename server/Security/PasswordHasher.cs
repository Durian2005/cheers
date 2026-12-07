using System.Security.Cryptography;

namespace Peerline.Server.Security;

/// <summary>
/// 口令哈希格式无法解析。调用方（注册/登录处理器）应把它映射为「输入格式非法」，
/// 而不是 500 —— 客户端可能传来了任何字节。
/// </summary>
/// <param name="message">人读的原因。</param>
/// <param name="inner">底层异常（如 base64 解码失败），保留它便于排查而不影响对外语义。</param>
public sealed class PasswordHashFormatException(string message, Exception? inner = null)
    : Exception(message, inner);

/// <summary>解析后的 <c>pbkdf2$&lt;iter&gt;$&lt;salt_b64&gt;$&lt;hash_b64&gt;</c> 三段。</summary>
/// <param name="Iterations">PBKDF2 迭代次数，协议下限 <see cref="PasswordHasher.MinIterations"/>。</param>
/// <param name="Salt">盐，原始字节（16 字节）。</param>
/// <param name="Hash">派生结果，原始字节（32 字节）。</param>
internal sealed record PasswordHashParts(int Iterations, byte[] Salt, byte[] Hash);

/// <summary>
/// 两段式口令哈希（docs/data-model.md §5）。
/// </summary>
/// <remarks>
/// 第一段由客户端完成（明文不出本机），本类只负责第二段与校验：
/// 对收到的 <b>整串</b>（含 <c>pbkdf2$…</c> 前缀）的 UTF-8 字节再做一次 PBKDF2。
/// 这样落库值与传输值不是同一个东西——即使数据库泄露，攻击者拿到的也不是能直接重放登录的串。
/// 顺带说明为什么不做「只哈希 hash 段」：那等于把第一段哈希原样留在库里，泄露即可重放，
/// 两段式就退化成一段式。
/// </remarks>
internal static class PasswordHasher
{
    /// <summary>迭代次数下限。低于它的串直接判为非法，防止降级到廉价暴力破解。</summary>
    public const int MinIterations = 10_000;

    /// <summary>盐长度（字节）。</summary>
    public const int SaltLength = 16;

    /// <summary>派生结果长度（字节）。</summary>
    public const int HashLength = 32;

    /// <summary>解析三段式格式。段数、base64、长度、迭代下限任一不满足都抛 <see cref="PasswordHashFormatException"/>。</summary>
    public static PasswordHashParts Parse(string value)
    {
        var parts = value.Split('$');
        if (parts.Length != 4 || parts[0] != "pbkdf2")
        {
            throw new PasswordHashFormatException("格式必须为 pbkdf2$<iter>$<salt_b64>$<hash_b64>");
        }

        if (!int.TryParse(parts[1], out var iterations) || iterations < MinIterations)
        {
            throw new PasswordHashFormatException($"迭代次数非法或低于下限 {MinIterations}");
        }

        byte[] salt;
        byte[] hash;
        try
        {
            salt = Convert.FromBase64String(parts[2]);
            hash = Convert.FromBase64String(parts[3]);
        }
        catch (FormatException ex)
        {
            throw new PasswordHashFormatException("盐或哈希不是合法 base64", ex);
        }

        if (salt.Length != SaltLength)
        {
            throw new PasswordHashFormatException($"盐长度应为 {SaltLength} 字节，实际 {salt.Length}");
        }

        if (hash.Length != HashLength)
        {
            throw new PasswordHashFormatException($"哈希长度应为 {HashLength} 字节，实际 {hash.Length}");
        }

        return new PasswordHashParts(iterations, salt, hash);
    }

    /// <summary>
    /// 注册时用：对客户端发来的 stage1 整串再做一次 PBKDF2，返回落库格式。
    /// 服务端盐随机生成；迭代次数沿用客户端声明的值——第二次哈希的成本与第一段对齐，
    /// 落库格式里的 iter 段也忠实反映实际参数。
    /// </summary>
    public static string SecondHash(string clientStage1)
    {
        // 解析不是为了取内容，而是把「客户端传了垃圾」挡在落库之前：格式合法才有资格成为凭据。
        var parts = Parse(clientStage1);
        var salt = RandomNumberGenerator.GetBytes(SaltLength);
        var hash = Rfc2898DeriveBytes.Pbkdf2(clientStage1, salt, parts.Iterations, HashAlgorithmName.SHA256, HashLength);
        return Format(parts.Iterations, salt, hash);
    }

    /// <summary>
    /// 登录时用：按落库串里的盐与迭代次数，对本次收到的 stage1 重算并与落库哈希比较。
    /// 收到的串格式非法直接返回 false（垃圾输入永远不该命中）；
    /// 落库串非法则抛异常——那是服务端自己的数据坏了，静默 false 会把故障藏进「密码错误」。
    /// </summary>
    public static bool Verify(string clientStage1, string storedHash)
    {
        var stored = Parse(storedHash);
        if (!IsWellFormed(clientStage1))
        {
            return false;
        }

        var computed = Rfc2898DeriveBytes.Pbkdf2(
            clientStage1, stored.Salt, stored.Iterations, HashAlgorithmName.SHA256, HashLength);

        // 常数时间比较：避免逐字节早退把「第几位不一致」泄露成计时侧信道。
        return CryptographicOperations.FixedTimeEquals(computed, stored.Hash);
    }

    /// <summary>落库 / 传输统一的串格式。</summary>
    public static string Format(int iterations, byte[] salt, byte[] hash)
        => $"pbkdf2${iterations}${Convert.ToBase64String(salt)}${Convert.ToBase64String(hash)}";

    /// <summary>
    /// 只判断「长得像不像 stage1」，不作为凭据合法性判定。
    /// </summary>
    /// <remarks>
    /// 公开是给改密码处理器用：它要在查库之前把垃圾输入挡掉，又不该重复一遍 try/catch。
    /// </remarks>
    public static bool IsWellFormed(string value)
    {
        try
        {
            _ = Parse(value);
            return true;
        }
        catch (PasswordHashFormatException)
        {
            return false;
        }
    }
}
