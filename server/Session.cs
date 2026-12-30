using System.Net.Security;
using System.Threading.Channels;
using MongoDB.Driver;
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
/// 否则「把 A 的在线状态推给 B」这类跨会话写操作，与本会话的 PONG 并发写同一条流时，
/// 两个 Task 的字节会交错，对端读到半个头就再也解不出帧。
///
/// <para>
/// 会话可以自我关闭（<see cref="Close"/>）：用于「同账号重复登录被顶掉」与
/// 「未认证就发业务帧」两条路径。关闭只停读循环，写循环继续把已入队的帧发完——
/// 否则对端只会看到连接被重置，而不是具体的 1003。
/// </para>
/// </remarks>
internal sealed class Session : IDisposable
{
    private readonly Stream _stream;
    private readonly string _remote;
    private readonly IUserStore _userStore;
    private readonly IFriendStore _friendStore;
    private readonly TokenIssuer _tokenIssuer;
    private readonly SessionRegistry _registry;
    private readonly IPresenceNotifier _presence;
    private readonly EndpointDirectory _directory;

    /// <summary>身份反查配额，每会话一份（全局闸门会让一个人刷爆后挡住所有人）。</summary>
    private readonly IdentifyRateLimiter _identifyLimiter = new();

    /// <summary>本会话的关闭信号。与进程级取消令牌取并集，任一触发都停止读循环。</summary>
    private readonly CancellationTokenSource _close = new();

    /// <summary>写队列。单读者（写任务），多写者（本会话与跨会话推送）。</summary>
    private readonly Channel<OutboundFrame> _outbound = Channel.CreateUnbounded<OutboundFrame>(
        new UnboundedChannelOptions { SingleReader = true, SingleWriter = false });

    public Session(
        Stream stream,
        string remote,
        IUserStore userStore,
        TokenIssuer tokenIssuer,
        IFriendStore friendStore,
        SessionRegistry? registry = null,
        IPresenceNotifier? presence = null,
        EndpointDirectory? directory = null)
    {
        _stream = stream;
        _remote = remote;
        _userStore = userStore;
        _tokenIssuer = tokenIssuer;
        _friendStore = friendStore;
        _registry = registry ?? new SessionRegistry();
        _presence = presence ?? NullPresenceNotifier.Instance;
        _directory = directory ?? new EndpointDirectory();
    }

    /// <summary>
    /// 登录成功后绑定的 userId；未登录为 null。生命周期与本会话一致，
    /// 连接断开会话对象被丢弃、身份随之消失——token 登记在 <see cref="TokenIssuer"/> 里另行保留。
    /// </summary>
    public string? UserId { get; private set; }

    /// <summary>本连接持有的 token。每个业务帧前用它判定「登录是否仍然有效」。</summary>
    public string? Token { get; private set; }

    /// <summary>对端地址，仅用于日志。</summary>
    public string Remote => _remote;

    /// <summary>本连接是否已完成登录。</summary>
    public bool IsAuthenticated => UserId is not null;

    /// <summary>
    /// 主动关闭本会话。可重复调用。
    /// </summary>
    /// <remarks>
    /// 只取消读循环：写循环用的是进程级令牌，会把已入队的应答（例如 1003）发完再退。
    /// </remarks>
    public void Close() => _close.Cancel();

    /// <summary>跑读循环，直到对端关闭、帧非法、被要求关闭或进程退出。</summary>
    public async Task RunAsync(CancellationToken cancellationToken)
    {
        // 读循环响应两条取消源；写循环只跟随进程退出（见 Close 的注释）。
        using var linked = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken, _close.Token);

        var writerTask = WriteLoopAsync(cancellationToken);

        try
        {
            while (!linked.IsCancellationRequested)
            {
                var (header, body) = await FrameReader.ReadAsync(_stream, linked.Token).ConfigureAwait(false);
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
            // 进程退出或本会话被要求关闭。
        }
        catch (ProtocolException ex)
        {
            // 帧头非法（版本不匹配、负载超长）：流已不可信，按协议 §2.3 直接断开。
            Console.WriteLine($"[cheers] 帧非法，断开 {_remote}：{ex.Message}");
        }
        finally
        {
            // 断开即下线：先摘目录登记（只摘自己那一条），再通知需要知道的人。
            // 顺序不能反——通知好友时对方查在线状态，此刻本会话必须已经不在表里。
            if (UserId is { } userId)
            {
                // 只有「我还是当前会话」才算真的下线：被顶掉的旧会话退出得晚，
                // 它若照样清端点、照样广播离线，好友会看到一个明明在线的人变灰，
                // 而且要连的人会查到一个刚被删掉的端点。三件事一起由这个返回值把关。
                if (_registry.Unregister(userId, this))
                {
                    // 端点跟着会话一起消失：留着会让好友查到一个已经没人监听的口。
                    _directory.Remove(userId);
                    await SafeNotifyAsync(userId, online: false).ConfigureAwait(false);
                }
            }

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

    /// <inheritdoc/>
    public void Dispose() => _close.Dispose();

    private async Task WriteLoopAsync(CancellationToken cancellationToken)
    {
        // 不把取消令牌传给 ReadAllAsync：写队列的结束由 TryComplete 表达，
        // 这样 Close() 之后 enqueue 完的帧仍能被写出。
        await foreach (var frame in _outbound.Reader.ReadAllAsync().ConfigureAwait(false))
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
            Console.WriteLine($"[cheers] 丢弃畸形帧 type={(byte)header.Type}：{ex.Message}");
            return;
        }

        if (message is null)
        {
            // 未知 type：向前兼容，忽略该帧（协议 §6）。
            return;
        }

        // 业务帧守卫（决策 D4）：LOGIN / REGISTER / ALLOC_ACCOUNT / PING 是唯一允许在
        // 未认证连接上出现的消息。其余任何帧都要求「本连接已登录 + token 未过期」，否则回 1003 并断开。
        //
        // 为什么 ALLOC_ACCOUNT 也在白名单里：注册要两步——先取号、再算 stage1、再提交，
        // 取号时连接还没登录，若不放开，新客户端连号都拿不到（protocol §3.3）。
        //
        // 为什么断开而不只是回错误：只要连接还活着，攻击者就能无限次重放试探，
        // 而「未登录就发业务帧」在正常客户端里根本不可能发生。
        if (message is not (Ping or Login or Register or AllocAccount)
            && !await EnsureAuthenticatedAsync(cancellationToken).ConfigureAwait(false))
        {
            return;
        }

        try
        {
            await DispatchCoreAsync(message, cancellationToken).ConfigureAwait(false);
        }
        catch (Exception ex) when (IsStorageFailure(ex, cancellationToken))
        {
            // 日志只记异常类型名：Mongo 写异常可能回显命令文档（含 passwordHash），绝不能落日志（AGENTS §11）。
            Console.Error.WriteLine(
                $"[cheers] 存储操作失败（type={(byte)message.Type}，{ex.GetType().Name}），按 1008 / 关闭会话处理");

            var failure = StorageFailureReply(message);
            if (failure is not null)
            {
                // 用 None 而不是可能已被取消的令牌：存储刚超时失败，这条 1008 必须尽力写出。
                await SendAsync(failure, CancellationToken.None).ConfigureAwait(false);
            }
            else
            {
                // 纯列表/端点查询的应答没有 code 字段，伪造空列表会把界面清空、伪造 online=false 会把在线好友判离线。
                // 关闭本会话（写循环排空后断开），客户端在途请求立即得 ConnectionLost 并 3s 自动重连。
                Close();
            }
        }
    }

    /// <summary>真正执行各业务处理器的分派。存储异常统一由外层 <see cref="DispatchAsync"/> 兜底。</summary>
    private async Task DispatchCoreAsync(IMessage message, CancellationToken cancellationToken)
    {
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
                    await BindIdentityAsync(ok.UserId, ok.Token).ConfigureAwait(false);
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

            case AllocAccount:
            {
                // 年份用服务端 UTC 时间：客户端的时钟不可信，而且同一套服务端必须给出同一套编号。
                var allocated = await AllocAccountHandler
                    .HandleAsync(_userStore, DateTime.UtcNow, cancellationToken)
                    .ConfigureAwait(false);

                await SendAsync(allocated, cancellationToken).ConfigureAwait(false);
                break;
            }

            case ChangePassword change:
            {
                // 守卫已保证 UserId 非空：74 不在白名单里，未登录连接走不到这条分支。
                var userId = UserId;
                if (userId is null)
                {
                    break;
                }

                var outcome = await ChangePasswordHandler
                    .HandleAsync(_userStore, userId, change, cancellationToken)
                    .ConfigureAwait(false);

                // 先回应答再撤销 token：撤销不影响已写出的帧，但顺序反过来会让
                // "改成功了却没收到结果"变成可能，客户端只会报一句登录失效。
                await SendAsync(outcome, cancellationToken).ConfigureAwait(false);

                if (outcome.Ok)
                {
                    // 改密码的语义就是"旧凭据立即作废"。撤销后本连接再发业务帧会被 1003 拒绝，
                    // 客户端据此回登录页用新密码重登（协议 §3.3）。
                    _tokenIssuer.RevokeUser(userId);
                    Console.WriteLine($"[cheers] 账号 {userId} 已改密码，token 已撤销，本连接随后失效");
                }

                break;
            }

            case FriendSearch search:
            {
                // 守卫已保证 UserId 非空；这里用局部变量而不是 `!`，避免将来守卫改动后
                // 变成空引用异常而编译器不报。
                var viewerId = UserId;
                if (viewerId is null)
                {
                    break;
                }

                var result = await FriendSearchHandler
                    .HandleAsync(_userStore, _friendStore, search, viewerId, cancellationToken)
                    .ConfigureAwait(false);

                await SendAsync(result, cancellationToken).ConfigureAwait(false);
                break;
            }

            case FriendAdd add:
            {
                var viewerId = UserId;
                if (viewerId is null)
                {
                    break;
                }

                var outcome = await FriendAddHandler
                    .HandleAsync(_userStore, _friendStore, add, viewerId, cancellationToken)
                    .ConfigureAwait(false);

                await SendAsync(outcome.Response, cancellationToken).ConfigureAwait(false);
                await PushAsync(add.ToUserId, outcome.Notification).ConfigureAwait(false);
                break;
            }

            case FriendPendingReq:
            {
                var viewerId = UserId;
                if (viewerId is null)
                {
                    break;
                }

                var result = await FriendPendingHandler
                    .HandleAsync(_friendStore, _userStore, viewerId, cancellationToken)
                    .ConfigureAwait(false);

                await SendAsync(result, cancellationToken).ConfigureAwait(false);
                break;
            }

            case FriendListReq:
            {
                var viewerId = UserId;
                if (viewerId is null)
                {
                    break;
                }

                var result = await FriendListHandler
                    .HandleAsync(_friendStore, _userStore, viewerId, _registry.IsOnline, cancellationToken)
                    .ConfigureAwait(false);

                await SendAsync(result, cancellationToken).ConfigureAwait(false);
                break;
            }

            case FriendAccept accept:
            {
                var viewerId = UserId;
                if (viewerId is null)
                {
                    break;
                }

                var outcome = await FriendAcceptHandler
                    .HandleAsync(_userStore, _friendStore, accept, viewerId, _registry.IsOnline, cancellationToken)
                    .ConfigureAwait(false);

                await SendAsync(outcome.Response, cancellationToken).ConfigureAwait(false);

                // 同意方自己也要收到 FRIEND_ADDED（协议 §3：双方都会收到），
                // 否则界面得在「拿到 ok 之后」自己拼一条好友项，两边逻辑就分叉了。
                if (outcome.SelfNotification is { } self)
                {
                    await SendAsync(self, cancellationToken).ConfigureAwait(false);
                }

                if (outcome.PeerUserId is { } peerUserId)
                {
                    await PushAsync(peerUserId, outcome.PeerNotification).ConfigureAwait(false);
                }

                break;
            }

            case FriendReject reject:
            {
                var viewerId = UserId;
                if (viewerId is null)
                {
                    break;
                }

                var result = await FriendRejectHandler
                    .HandleAsync(_friendStore, reject, viewerId, cancellationToken)
                    .ConfigureAwait(false);

                await SendAsync(result, cancellationToken).ConfigureAwait(false);
                break;
            }

            case ProfileUpdate update:
            {
                var viewerId = UserId;
                if (viewerId is null)
                {
                    break;
                }

                var outcome = await ProfileHandler
                    .HandleAsync(_userStore, _friendStore, update, viewerId, cancellationToken)
                    .ConfigureAwait(false);

                // 先回本人的应答，再推好友：好友连接抖动不该让"改自己昵称"失败。
                await SendAsync(outcome.Response, cancellationToken).ConfigureAwait(false);

                if (outcome.Notification is { } profile)
                {
                    // PushAsync 内部按在线目录投递、离线即丢弃（协议 §3.3：只推在线好友）。
                    foreach (var friendId in outcome.FriendIds)
                    {
                        await PushAsync(friendId, profile).ConfigureAwait(false);
                    }
                }

                break;
            }

            case Endpoint endpoint:
            {
                // 这一帧没有响应帧（协议 §3）：报上来的东西不需要回执。
                // 登记失败只记日志，不让客户端因为"端点没登记上"被断连——
                // 它下次上报或重连还会再报一次。
                var viewerId = UserId;
                if (viewerId is null)
                {
                    break;
                }

                EndpointHandler.Handle(_directory, endpoint, viewerId, _remote);
                break;
            }

            case PeerQuery query:
            {
                var viewerId = UserId;
                if (viewerId is null)
                {
                    break;
                }

                var result = await PeerQueryHandler
                    .HandleAsync(_friendStore, _directory, query, viewerId, cancellationToken)
                    .ConfigureAwait(false);

                await SendAsync(result, cancellationToken).ConfigureAwait(false);
                break;
            }

            case PeerIdentifyReq identify:
            {
                var viewerId = UserId;
                if (viewerId is null)
                {
                    break;
                }

                var result = await PeerIdentifyHandler
                    .HandleAsync(
                        _friendStore, _directory, identify, viewerId, _identifyLimiter, cancellationToken)
                    .ConfigureAwait(false);

                await SendAsync(result, cancellationToken).ConfigureAwait(false);
                break;
            }

            default:
                // 业务帧已通过鉴权守卫，但处理器还没接上（T2.2 起逐个接入）。
                Console.WriteLine($"[cheers] 暂未处理的消息 {message.Type}（来自 {_remote}）");
                break;
        }
        }

    /// <summary>
    /// 判断是否属于「服务端存储暂不可用」：Mongo 驱动异常、驱动/命令超时，或非本会话取消导致的取消。
    /// 进程退出（cancellationToken 已取消）不算存储故障，照常抛出让会话退出。
    /// </summary>
    private static bool IsStorageFailure(Exception ex, CancellationToken cancellationToken) =>
        ex is MongoException or TimeoutException
        || (ex is OperationCanceledException && !cancellationToken.IsCancellationRequested);

    /// <summary>
    /// 为带错误字段的请求构造 <c>1008</c> 失败应答；返回 <c>null</c> 表示该应答无 <c>code</c> 字段，
    /// 调用方应关闭会话而不是伪造空结果。<c>PEER_IDENTIFY</c> 例外：<c>userId:null</c> 本来就是「归属未知」的安全语义。
    /// </summary>
    private static IMessage? StorageFailureReply(IMessage request) => request switch
    {
        AllocAccount => new AllocAccountOk(string.Empty, ErrorCodes.StorageUnavailable, StorageFailureMessage),
        Login => new LoginErr(ErrorCodes.StorageUnavailable, StorageFailureMessage),
        Register => new RegisterResult(false, ErrorCodes.StorageUnavailable, StorageFailureMessage),
        ChangePassword => new ChangePasswordResult(false, ErrorCodes.StorageUnavailable, StorageFailureMessage),
        FriendAdd => new FriendAddResult(false, ErrorCodes.StorageUnavailable, StorageFailureMessage),
        FriendAccept => new FriendAcceptResult(false, ErrorCodes.StorageUnavailable, StorageFailureMessage),
        FriendReject => new FriendRejectResult(false, ErrorCodes.StorageUnavailable, StorageFailureMessage),
        ProfileUpdate => new ProfileUpdated(false, ErrorCodes.StorageUnavailable, StorageFailureMessage, User: null),
        PeerIdentifyReq => new PeerIdentify(UserId: null),
        _ => null,
    };

    /// <summary>1008 统一文案：与 <c>docs/protocol.md</c> §3.3 一致。</summary>
    private const string StorageFailureMessage = "服务存储暂不可用，请稍后重试";

    /// <summary>
    /// 校验本连接的业务帧资格。不通过时回 1003 并关闭会话。
    /// </summary>
    private async ValueTask<bool> EnsureAuthenticatedAsync(CancellationToken cancellationToken)
    {
        if (UserId is { } userId && Token is { } token && _tokenIssuer.Validate(token))
        {
            return true;
        }

        // 未登录发业务帧 = 协议违规；token 过期 = 会话失效。两者对客户端是同一件事：
        // 重新走一遍登录。日志只记地址，不记 token（AGENTS §11）。
        Console.WriteLine($"[cheers] 拒绝未认证请求，断开 {_remote}（user={UserId ?? "未登录"}）");

        await SendAsync(
            new LoginErr(ErrorCodes.InvalidToken, "登录已失效，请重新登录"),
            cancellationToken).ConfigureAwait(false);

        // 关闭只停读循环，上面这条 1003 仍会被写循环发出去。
        Close();
        return false;
    }

    /// <summary>
    /// 绑定登录身份：写本会话字段、登记在线目录、顶掉同账号的旧会话、广播上线。
    /// </summary>
    private async ValueTask BindIdentityAsync(string userId, string token)
    {
        UserId = userId;
        Token = token;

        var evicted = _registry.Register(userId, this);
        if (evicted is not null)
        {
            // 决策 D5：新连接生效，旧连接让位。旧会话自己会在 finally 里摘登记，
            // 而那时登记的已经是本会话（Unregister 会判等跳过），不会误删。
            Console.WriteLine($"[cheers] 账号 {userId} 重复登录，断开旧会话 {evicted.Remote}");
            evicted.Close();
        }

        await SafeNotifyAsync(userId, online: true).ConfigureAwait(false);
    }

    /// <summary>
    /// 把一条推送投递到目标用户的会话。
    /// </summary>
    /// <remarks>
    /// 目标不在线就丢弃——数据已经落库，对方上线后拉「待处理」列表仍能看到，
    /// 不需要服务端代存待推队列（ADR-002 的同一个原则：服务端不替用户保管业务数据）。
    /// </remarks>
    private async ValueTask PushAsync(string targetUserId, IMessage? notification)
    {
        if (notification is null)
        {
            return;
        }

        var target = _registry.Find(targetUserId);
        if (target is null || ReferenceEquals(target, this))
        {
            return;
        }

        try
        {
            // 用 None 而不是本会话的令牌：接收方能否收到，不该取决于发送方的会话状态。
            await target.SendAsync(notification, CancellationToken.None).ConfigureAwait(false);
        }
        catch (ChannelClosedException)
        {
            // 对方恰好在这一瞬间断开：申请已落库，属于可接受的丢失。
        }
    }

    /// <summary>
    /// 广播在线状态。**任何异常都在这里吞掉**：一个用户上线失败不该把他的会话弄挂，
    /// 也不该让别人的推送失败冒泡成本连接的断开原因。
    /// </summary>
    private async ValueTask SafeNotifyAsync(string userId, bool online)
    {
        try
        {
            // 用 None 而非当前令牌：会话正在收尾，通知仍应尽力送达。
            await _presence.NotifyAsync(userId, online, CancellationToken.None).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            Console.WriteLine($"[cheers] 在线状态广播失败（user={userId}，online={online}）：{ex.Message}");
        }
    }

    private readonly record struct OutboundFrame(FrameHeader Header, byte[] Body);
}
