using System.Text.RegularExpressions;

namespace Peerline.Server;

/// <summary>
/// 账号编号的格式、生成与归一化。编号即 <c>users.username</c>，由服务端分配。
/// </summary>
/// <remarks>
/// 为什么单独一个类：格式规则同时被"分配"（<see cref="Format"/>）、"注册校验"
/// （<see cref="IsValid"/>）与"登录/搜索归一化"（<see cref="Normalize"/>）三处使用。
/// 三处各写一份正则，改格式时会漏掉一处——漏掉登录那一处，用户输小写编号就登不进来。
/// 格式见 protocol.md §3.3 与 data-model §2.1：<c>U-&lt;四位年&gt;-&lt;四位以上序号&gt;</c>。
/// </remarks>
internal static partial class AccountNumber
{
    /// <summary>编号格式：`U-2026-0001`；序号超过 9999 自然变成 5 位，故用 `\d{4,}`。</summary>
    [GeneratedRegex(@"^U-\d{4}-\d{4,}$")]
    private static partial Regex FormatRegex();

    /// <summary>不区分大小写的编号外形判定，用于决定要不要归一化。</summary>
    [GeneratedRegex(@"^[uU]-\d{4}-\d{4,}$")]
    private static partial Regex ShapeRegex();

    /// <summary>把年份与序号拼成编号。年份按 4 位补零，序号至少 4 位。</summary>
    public static string Format(int year, long sequence) => $"U-{year:D4}-{sequence:D4}";

    /// <summary>是否为合法编号形态。注册只接受这种 <c>username</c>——自选用户名一律拒绝。</summary>
    public static bool IsValid(string value) => FormatRegex().IsMatch(value);

    /// <summary>登录与好友搜索前的归一化：去空白，编号形态才转大写。</summary>
    /// <remarks>
    /// 用户抄编号时写成小写 <c>u-2026-0001</c> 是常态，而库里存的是大写。但**只对编号形态转大写**：
    /// 编号体系上线前注册的账号（如演示账号 <c>demo_a</c>）名字里本来就有小写，
    /// 一律 ToUpperInvariant 会把这些历史账号的登录与搜索全部弄坏——那不是"规范化"，是数据丢失。
    /// </remarks>
    public static string Normalize(string value)
    {
        var trimmed = value.Trim();
        return ShapeRegex().IsMatch(trimmed) ? trimmed.ToUpperInvariant() : trimmed;
    }
}
