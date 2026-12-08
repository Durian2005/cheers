using System.Text.RegularExpressions;

namespace Peerline.Server;

/// <summary>
/// 账号编号的格式、生成与归一化。编号即 <c>users.username</c>，由服务端分配。
/// </summary>
/// <remarks>
/// 为什么单独一个类：格式规则同时被"分配"（<see cref="Format"/>）、"注册校验"
/// （<see cref="IsValid"/>）与"登录/搜索归一化"（<see cref="Normalize"/>）三处使用。
/// 三处各写一份正则，改格式时会漏掉一处——漏掉登录那一处，用户输小写编号就登不进来。
/// 格式见 protocol.md §3.3 与 data-model §2.1：<c>&lt;四位年&gt;&lt;五位序号&gt;</c>，如 <c>202600001</c>。
/// 改版前是 <c>U-2026-0001</c>，存量账号未迁移时仍是那种形态，登录与搜索必须照样认——
/// 所以"形态校验"（<see cref="IsValid"/>，只给注册用）与"归一化"（<see cref="Normalize"/>）分开。
/// </remarks>
internal static partial class AccountNumber
{
    /// <summary>新编号形态：`202600001`。序号溢出五位会变十位，故用 `\d{9,}` 而不是死锁九位。</summary>
    [GeneratedRegex(@"^\d{9,}$")]
    private static partial Regex FormatRegex();

    /// <summary>改版前的编号形态 `U-2026-0001`。只用于决定要不要转大写，不再接受新分配。</summary>
    [GeneratedRegex(@"^[uU]-\d{4}-\d{4,}$")]
    private static partial Regex LegacyShapeRegex();

    /// <summary>把年份与序号拼成编号：四位年 + 五位序号，如 <c>202600001</c>。</summary>
    public static string Format(int year, long sequence) => $"{year:D4}{sequence:D5}";

    /// <summary>是否为合法编号形态。注册只接受这种 <c>username</c>——自选用户名一律拒绝。</summary>
    public static bool IsValid(string value) => FormatRegex().IsMatch(value);

    /// <summary>登录与好友搜索前的归一化：去空白，改版前的编号形态才转大写。</summary>
    /// <remarks>
    /// 新编号是纯数字，没有大小写问题。**只对旧形态 `u-2026-0001` 转大写**：
    /// 编号体系上线前注册的账号（如演示账号 <c>demo_a</c>）名字里本来就有小写，
    /// 一律 ToUpperInvariant 会把这些历史账号的登录与搜索全部弄坏——那不是"规范化"，是数据丢失。
    /// </remarks>
    public static string Normalize(string value)
    {
        var trimmed = value.Trim();
        return LegacyShapeRegex().IsMatch(trimmed) ? trimmed.ToUpperInvariant() : trimmed;
    }
}
