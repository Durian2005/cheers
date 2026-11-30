namespace Peerline.Server.Protocol;

/// <summary>
/// 控制通道错误码（docs/protocol.md §5）。协议文档是真源，这里只是让代码里不出现裸数字。
/// </summary>
internal static class ErrorCodes
{
    /// <summary>用户名或密码错误。错误与不存在**逐字符同响应**，不泄露账号存在性（FR-A2）。</summary>
    public const ushort BadCredentials = 1001;

    /// <summary>用户名已存在。</summary>
    public const ushort UsernameTaken = 1002;

    /// <summary>token 无效或过期。</summary>
    public const ushort InvalidToken = 1003;

    /// <summary>输入格式非法。服务端不能信任客户端本地校验，垃圾输入在这里兜底。</summary>
    public const ushort InvalidInput = 1007;
}
