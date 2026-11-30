using System.Net.Security;
using System.Threading.Channels;
using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Net;
using Peerline.Server.Protocol;
using Peerline.Server.Security;

namespace Peerline.Server;

/// <summary>
/// 一条已建立 TLS 的控制通道会话：读帧 → 分发 → 由写队列串行写回。
/// </summary>
/// <remarks>
/// 读与写拆成两个任务：读循环只负责解析，所有响应投递给写队列，由唯一的写任务按序写出。
/// 否则将来「把 A 的在线状态推给 B」这类跨会话写操作，与本会话的 PONG 并发写同一条流时，
/// 两个 Task 的字节会交错，对端读到半个头就再也解不出帧。
/// </remarks>
internal sealed class Session
{
    private readonly Stream _stream;
    private readonly string _remote;
    private readonly IUserStore _userStore;
    private readonly TokenIssuer _tokenIssuer;

    /// <summary>写队列。单读者（写任务），多写者（本会话与未来的跨会话推送）。</summary>
    private readonly Channel<OutboundFrame> _outbound = Channel.CreateUnbounded<OutboundFrame>(
        new UnboundedChannelOptions { SingleReader = true, SingleWriter = false });

    public Session(Stream stream, string remote, IUserStore userStore, TokenIssuer tokenIssuer)
    {
        _stream = stream;
        _remote = remote;
        _userStore = userStore;
        _tokenIssuer = tokenIssuer;
    }

    /// <summary>
    /// 登录成功后绑定的 userId；未登录为 null。生命周期与本会话一致，
    /// 连接断开会话对象被丢弃、身份随之消失——token 登记在 <see cref="TokenIssuer"/> 里另行保留。
    /// </summary>
    public string? UserId { get; private set; }

    /// <summary>对端地址，仅用于日志。</summary>
    public string Remote => _remote;

    /// <summary>跑读循环，直到对端关闭、帧非法或进程退出。</summary>
    public async Task RunAsync(CancellationToken cancellationToken)
    {
        var writerTask = WriteLoopAsync(cancellationToken);

        try
        {
            while (!cancellationToken.IsCancellationRequested)
            {
                var (header, body) = await FrameReader.ReadAsync(_stream, cancellationToken).ConfigureAwait(false);
                await DispatchAsync(header, body, cancellationToken).ConfigureAwait(false);
            }
        }
        catch (EndOfStreamException)
        {
            // 对端正常关闭。
        }
        catch (IOException)
        {
            // 连接被重置 / 网线拔了，都按断开处理。
        }
        catch (OperationCanceledException)
        {
            // 进程退出。
        }
        catch (ProtocolException ex)
        {
            // 帧头非法（版本不匹配、负载超长）：流已不可信，按协议 §2.3 直接断开。
            Console.WriteLine($"[peerline] 帧非法，断开 {_remote}：{ex.Message}");
        }
        finally
        {
            // 读循环结束时关闭写队列，让写任务把已入队的帧发完再退出。
            _outbound.Writer.TryComplete();
            try
            {
                await writerTask.ConfigureAwait(false);
            }
            catch (IOException)
            {
                // 对端已断开，写失败属于正常结局。
            }
            catch (OperationCanceledException)
            {
            }
        }
    }

    /// <summary>把一条消息排进写队列。所有响应与推送都必须走这里。</summary>
    public ValueTask SendAsync(IMessage message, CancellationToken cancellationToken)
    {
        var body = MessageCodec.Encode(message);
        var header = FrameHeader.Create(message.Type, (uint)body.Length);
        return _outbound.Writer.WriteAsync(new OutboundFrame(header, body), cancellationToken);
    }

    private async Task WriteLoopAsync(CancellationToken cancellationToken)
    {
        await foreach (var frame in _outbound.Reader.ReadAllAsync(cancellationToken).ConfigureAwait(false))
        {
            await FrameWriter.WriteAsync(_stream, frame.Header, frame.Body, cancellationToken).ConfigureAwait(false);
        }
    }

    private async Task DispatchAsync(FrameHeader header, byte[] body, CancellationToken cancellationToken)
    {
        IMessage? message;
        try
        {
            message = MessageCodec.Decode(header.Type, body);
        }
        catch (ProtocolException ex)
        {
            // 畸形 JSON 只丢这一帧、保留连接（协议 §2.3）。日志只记类型，绝不记正文。
            Console.WriteLine($"[peerline] 丢弃畸形帧 type={(byte)header.Type}：{ex.Message}");
            return;
        }

        if (message is null)
        {
            // 未知 type：向前兼容，忽略该帧（协议 §6）。
            return;
        }

        switch (message)
        {
            case Ping:
                await PingHandler.HandleAsync(this, cancellationToken).ConfigureAwait(false);
                break;

            case Login login:
            {
                var result = await LoginHandler.HandleAsync(
                    _userStore, _tokenIssuer, login, UserId, cancellationToken).ConfigureAwait(false);
                if (result is LoginOk ok)
                {
                    UserId = ok.UserId;
                }

                await SendAsync(result, cancellationToken).ConfigureAwait(false);
                break;
            }

            case Register register:
            {
                var result = await RegisterHandler.HandleAsync(_userStore, register, cancellationToken).ConfigureAwait(false);
                await SendAsync(result, cancellationToken).ConfigureAwait(false);
                break;
            }

            default:
                // M0 只实现 PING；其余消息在 M1–M3 逐个接入处理器。
                Console.WriteLine($"[peerline] 暂未处理的消息 {message.Type}（来自 {_remote}）");
                break;
        }
    }

    private readonly record struct OutboundFrame(FrameHeader Header, byte[] Body);
}
