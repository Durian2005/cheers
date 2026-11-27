namespace Peerline.Server.Protocol;

/// <summary>
/// 协议层错误：帧头非法、负载不是合法 JSON、编解码契约被破坏。
/// </summary>
/// <remarks>
/// 单独一个异常类型，是为了让会话循环能区分「这一帧不可信」与「本机 bug / IO 断流」：
/// 前者记 warn 后丢帧或断连，后者要往上冒泡。
/// </remarks>
public sealed class ProtocolException : Exception
{
    /// <summary>用说明信息构造。</summary>
    public ProtocolException(string message)
        : base(message)
    {
    }

    /// <summary>带内部异常构造，保留原始解析错误便于排查。</summary>
    public ProtocolException(string message, Exception innerException)
        : base(message, innerException)
    {
    }
}
