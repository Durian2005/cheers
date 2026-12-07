using System.Text;

namespace Peerline.Server;

/// <summary>
/// 把标准输出与标准错误同时镜像到日志文件。
/// </summary>
/// <remarks>
/// 服务端平时由桌面启动器在隐藏窗口里拉起，用户看不到控制台。用「启动器重定向 stdout」
/// 的做法会踩一个坑：PowerShell 5.1 的 <c>Start-Process</c> 把 <c>$env</c> 逐条塞进一个
/// 大小写不敏感的字典，机器上同时存在 <c>PATH</c> 与 <c>Path</c> 这类同名变量时直接抛
/// 「已添加项」，启动流程当场结束（实测踩过，见 AGENTS.md §8）。
/// 因此日志改由服务端自己落盘：不依赖任何外部重定向，路径固定，排错不必再猜窗口在哪。
/// 文件打不开（目录只读、被占用）时静默退回纯 stdio——不能因为写日志失败而拖垮服务。
/// </remarks>
internal static class ServerLog
{
    /// <summary>日志目录：<c>%LOCALAPPDATA%\PeerLineData</c>，与证书目录同级。</summary>
    private static string LogDirectory => Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
        "PeerLineData");

    /// <summary>当前日志文件路径；未启用文件日志时为 <c>null</c>。</summary>
    public static string? LogFile { get; private set; }

    /// <summary>
    /// 开始把后续 <see cref="Console"/> 输出镜像到文件。
    /// </summary>
    /// <param name="port">
    /// 监听端口，用于区分同时存在的多实例（9000 正式、9100/9200 验收脚本自起）；
    /// 传 0 表示还没解析出端口（配置非法），落到 <c>server.log</c>。
    /// </param>
    public static void Attach(int port)
    {
        var fileName = port > 0 ? $"server-{port}.log" : "server.log";
        var fullPath = Path.Combine(LogDirectory, fileName);

        try
        {
            Directory.CreateDirectory(LogDirectory);
            var file = new StreamWriter(
                fullPath,
                append: false,
                new UTF8Encoding(encoderShouldEmitUTF8Identifier: false))
            {
                // 每行立即落盘：进程被强杀时最后一条日志必须还在，排错全靠它。
                AutoFlush = true,
            };

            // 先取出原 writer 再 SetOut，否则 SetOut 之后 Console.Out 已是新对象，会自己套自己。
            var stdout = Console.Out;
            var stderr = Console.Error;
            Console.SetOut(new TeeWriter(stdout, file));
            Console.SetError(new TeeWriter(stderr, file));
            LogFile = fullPath;
        }
        catch (Exception)
        {
            // 写不了文件不是致命问题：stdio 仍然可用，前台运行时照样看得到输出。
            LogFile = null;
        }
    }

    /// <summary>把写操作复制到两个 writer 的最小实现。</summary>
    private sealed class TeeWriter : TextWriter
    {
        private readonly TextWriter _primary;
        private readonly TextWriter _mirror;

        public TeeWriter(TextWriter primary, TextWriter mirror)
        {
            _primary = primary;
            _mirror = mirror;
        }

        public override Encoding Encoding => _primary.Encoding;

        public override void Write(char value)
        {
            _primary.Write(value);
            _mirror.Write(value);
        }

        public override void Write(string? value)
        {
            _primary.Write(value);
            _mirror.Write(value);
        }

        public override void WriteLine(string? value)
        {
            _primary.WriteLine(value);
            _mirror.WriteLine(value);
        }

        public override void Flush()
        {
            _primary.Flush();
            _mirror.Flush();
        }
    }
}
