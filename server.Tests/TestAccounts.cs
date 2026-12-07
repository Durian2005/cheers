using Peerline.Server;

namespace Peerline.Server.Tests;

/// <summary>
/// 测试用账号名 → 合法账号编号的登记表。
/// </summary>
/// <remarks>
/// 注册接口只接受服务端分配的编号形态（`U-年份-序号`，protocol §3.3），而用例里写
/// `"flow_alice"` 这种可读名字才好维护。这里把可读名映射成编号，**同一名字永远拿到同一个号**，
/// 注册、登录、查库三处都过这一层，断言才对得上。
///
/// <para>
/// 用登记表 + 递增而不是哈希取模：哈希会碰撞，而每一次碰撞都是一个随机的红灯，
/// 排查起来还会被误认为业务逻辑坏了。编号分配在进程内共享，测试并行也不冲突。
/// </para>
/// </remarks>
internal static class TestAccounts
{
    private static readonly Dictionary<string, string> Numbers = new(StringComparer.Ordinal);
    private static readonly object Gate = new();
    private static int _next;

    /// <summary>把可读账号名映射成编号；已经是编号形态的直接返回。</summary>
    public static string Number(string name)
    {
        if (name.StartsWith("U-", StringComparison.Ordinal))
        {
            return name;
        }

        lock (Gate)
        {
            if (!Numbers.TryGetValue(name, out var number))
            {
                number = AccountNumber.Format(2026, ++_next);
                Numbers[name] = number;
            }

            return number;
        }
    }
}
