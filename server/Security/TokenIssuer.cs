using System.Collections.Concurrent;
using System.Security.Cryptography;

namespace Peerline.Server.Security;

/// <summary>
/// 登录 token 签发与内存登记。
/// </summary>
/// <remarks>
/// token 是后续所有控制帧的归属凭据（协议 §3）：M1 只签发不逐帧校验（D2 决策，
/// M1 没有可校验的业务帧）；字典留给 M2 的逐帧归属校验与端点发现使用。
/// 只存内存、不落库：进程重启即全员失效，客户端凭 <c>passwordHash</c> 重登即可——
/// 把 token 写进库反而引入一份需要清理与过期的状态，M1 不值得。
/// </remarks>
internal sealed class TokenIssuer
{
    /// <summary>token → userId。单进程内唯一；并发由 ConcurrentDictionary 兜住。</summary>
    private readonly ConcurrentDictionary<string, string> _tokens = new();

    /// <summary>签发 64 位小写十六进制 token（32 字节随机数），并登记归属。</summary>
    public string Issue(string userId)
    {
        // 随机 256 bit，不编码任何明文信息；小写与 userId 的 hex 口径一致。
        var token = Convert.ToHexString(RandomNumberGenerator.GetBytes(32)).ToLowerInvariant();
        _tokens[token] = userId;
        return token;
    }

    /// <summary>按 token 查归属；M2 起逐帧校验用。</summary>
    public bool TryGetUserId(string token, out string userId)
        => _tokens.TryGetValue(token, out userId!);
}
