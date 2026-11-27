namespace Peerline.Server.Security;

/// <summary>
/// 身份文件不可用（损坏、缺失一半、无法解析）。
/// </summary>
/// <remarks>
/// 这类失败**不允许自动重建证书**：悄悄换一张证书，会让所有已信任本机的对端校验失败，
/// 现场表现却像"网络问题"。必须显式报错，由人来决定是否删目录重置身份。
/// </remarks>
public sealed class IdentityException : Exception
{
    /// <summary>用说明信息构造。</summary>
    public IdentityException(string message)
        : base(message)
    {
    }

    /// <summary>带内部异常构造，保留底层解析错误。</summary>
    public IdentityException(string message, Exception innerException)
        : base(message, innerException)
    {
    }
}
