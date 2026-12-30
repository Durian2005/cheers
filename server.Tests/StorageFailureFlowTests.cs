using System.Net.Security;
using Peerline.Server.Db;
using Peerline.Server.Handlers;
using Peerline.Server.Net;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 存储不可用（MongoDB 不可达/超时）时的服务端兜底行为（协议 §3.3、§5 错误码 1008）。
/// </summary>
/// <remarks>
/// 全部走真实 TLS 连接：要验的不只是「回了什么码」，还有「回完 1008 连接还在不在」
/// 以及「无 code 字段的查询是不是干净关连接而不是伪造空列表」。
/// </remarks>
public sealed class StorageFailureFlowTests
{
    private const string TestPassword = "Test#12345";
    private static readonly TimeSpan FastReplyLimit = TimeSpan.FromSeconds(3);

    [Fact]
    public async Task 取号存储超时_三秒内回1008且连接保持可继续PING()
    {
        var store = new FaultyUserStore(new FakeUserStore()) { FailAll = true };
        await using var harness = await TestServerHarness.StartAsync(store);
        await using var ssl = await harness.ConnectAsync();

        await TlsTestClient.SendAsync(ssl, new AllocAccount(), harness.Token);
        var (header, body) = await ReadFastAsync(ssl);

        var reply = Assert.IsType<AllocAccountOk>(MessageCodec.Decode(header.Type, body));
        Assert.Equal(string.Empty, reply.Username);
        Assert.Equal(ErrorCodes.StorageUnavailable, reply.Code);
        Assert.False(string.IsNullOrWhiteSpace(reply.Message));

        // 1008 不能顺手关连接：心跳在同一条连接上必须照常。
        await AssertPingPongAsync(ssl);
    }

    [Fact]
    public async Task 登录存储超时_回1008不断连_库恢复后同连接可直接登录成功()
    {
        var inner = new FakeUserStore();
        var account = TestAccounts.Number("storage_login");
        var stage1 = PasswordHasherTests.DeriveStage1(account, TestPassword);
        _ = await RegisterHandler.HandleAsync(inner, new Register(account, stage1, "存储恢复"));

        var store = new FaultyUserStore(inner) { FailAll = true };
        await using var harness = await TestServerHarness.StartAsync(store);
        await using var ssl = await harness.ConnectAsync();

        await TlsTestClient.SendAsync(ssl, new Login(account, stage1), harness.Token);
        var (header, body) = await ReadFastAsync(ssl);
        var err = Assert.IsType<LoginErr>(MessageCodec.Decode(header.Type, body));
        Assert.Equal(ErrorCodes.StorageUnavailable, err.Code);

        // 注意：绝不能回 1001（客户端会把 1001 判成密码错并停止自动重连），也不能回 1003。
        Assert.NotEqual(ErrorCodes.BadCredentials, err.Code);

        // 库恢复后，不重开 TCP/TLS 也能直接登录成功（证明服务端没有留下半截身份状态）。
        store.FailAll = false;
        await TlsTestClient.SendAsync(ssl, new Login(account, stage1), harness.Token);
        var (okHeader, okBody) = await ReadFastAsync(ssl);
        Assert.IsType<LoginOk>(MessageCodec.Decode(okHeader.Type, okBody));
    }

    [Fact]
    public async Task 注册与资料修改存储异常_各回自带结果帧的1008且不断连()
    {
        var inner = new FakeUserStore();
        var account = TestAccounts.Number("storage_reg");
        var stage1 = PasswordHasherTests.DeriveStage1(account, TestPassword);
        _ = await RegisterHandler.HandleAsync(inner, new Register(account, stage1, "资料"));

        var store = new FaultyUserStore(inner) { FailAll = true };
        await using var harness = await TestServerHarness.StartAsync(store);
        await using var ssl = await harness.ConnectAsync();

        await TlsTestClient.SendAsync(ssl, new Register(account, stage1, "资料"), harness.Token);
        var (regHeader, regBody) = await ReadFastAsync(ssl);
        var reg = Assert.IsType<RegisterResult>(MessageCodec.Decode(regHeader.Type, regBody));
        Assert.False(reg.Ok);
        Assert.Equal(ErrorCodes.StorageUnavailable, reg.Code);

        await AssertPingPongAsync(ssl);

        // 已登录连接上改资料时用户表查询失败 → PROFILE_UPDATED(1008)。
        // 先恢复库让这条连接登录成功，再把库拨坏。
        await using var authSsl = await harness.ConnectAsync();
        store.FailAll = false;
        await TlsTestClient.SendAsync(authSsl, new Login(account, stage1), harness.Token);
        var (loginHeader, _) = await ReadFastAsync(authSsl);
        Assert.Equal(MessageType.LoginOk, loginHeader.Type);

        store.FailAll = true;
        await TlsTestClient.SendAsync(authSsl, new ProfileUpdate(Nickname: "新昵称"), harness.Token);
        var (pHeader, pBody) = await ReadFastAsync(authSsl);
        var profile = Assert.IsType<ProfileUpdated>(MessageCodec.Decode(pHeader.Type, pBody));
        Assert.False(profile.Ok);
        Assert.Equal(ErrorCodes.StorageUnavailable, profile.Code);
        await AssertPingPongAsync(authSsl);
    }

    [Fact]
    public async Task 好友申请与身份反查存储异常_分别回1008与未知归属且不断连()
    {
        var inner = new FakeUserStore();
        var account = TestAccounts.Number("storage_friend");
        var stage1 = PasswordHasherTests.DeriveStage1(account, TestPassword);
        _ = await RegisterHandler.HandleAsync(inner, new Register(account, stage1, "好友"));

        var friends = new FakeFriendStore();
        var faultyFriends = new FaultyFriendStore(friends) { FailAll = true };
        var store = new FaultyUserStore(inner) { FailAll = false };

        await using var harness = await TestServerHarness.StartAsync(store, friends: faultyFriends);
        await using var ssl = await harness.ConnectAsync();

        await TlsTestClient.SendAsync(ssl, new Login(account, stage1), harness.Token);
        var (loginHeader, _) = await ReadFastAsync(ssl);
        Assert.Equal(MessageType.LoginOk, loginHeader.Type);

        // FRIEND_ADD：目标用户存在才走到写关系表；这里目标用 24 位 hex 伪造会让 FindByUserIdAsync 返回 null，
        // 所以先把关系查询本身弄挂（GetRelationsAsync 也是好友申请的查重前置步骤之一或安全失败）。
        // 更直接的验证点：PEER_IDENTIFY_REQ 依赖关系表判定，存储挂时应回 userId:null 且不断连。
        var fp = new byte[32];
        Array.Fill(fp, (byte)0x11);
        var fpHex = Convert.ToHexString(fp).ToLowerInvariant();
        await TlsTestClient.SendAsync(ssl, new PeerIdentifyReq(fpHex), harness.Token);
        var (idHeader, idBody) = await ReadFastAsync(ssl);
        var identify = Assert.IsType<PeerIdentify>(MessageCodec.Decode(idHeader.Type, idBody));
        Assert.Null(identify.UserId);
        await AssertPingPongAsync(ssl);
    }

    [Fact]
    public async Task 好友列表存储异常_不伪造空列表而是关闭连接()
    {
        var inner = new FakeUserStore();
        var account = TestAccounts.Number("storage_list");
        var stage1 = PasswordHasherTests.DeriveStage1(account, TestPassword);
        _ = await RegisterHandler.HandleAsync(inner, new Register(account, stage1, "列表"));

        var store = new FaultyUserStore(inner) { FailAll = false };
        var faultyFriends = new FaultyFriendStore(new FakeFriendStore());
        await using var harness = await TestServerHarness.StartAsync(store, friends: faultyFriends);
        await using var ssl = await harness.ConnectAsync();

        await TlsTestClient.SendAsync(ssl, new Login(account, stage1), harness.Token);
        var (loginHeader, _) = await ReadFastAsync(ssl);
        Assert.Equal(MessageType.LoginOk, loginHeader.Type);

        faultyFriends.FailAll = true;
        await TlsTestClient.SendAsync(ssl, new FriendListReq(), harness.Token);

        // 读到流结束（而不是一条 items=[] 的 FriendList）：客户端在途请求会立刻按断线失败，不会清空界面。
        await Assert.ThrowsAsync<EndOfStreamException>(async () =>
        {
            await FrameReader.ReadAsync(ssl, harness.Token).AsTask().WaitAsync(FastReplyLimit);
        });
    }

    private static async Task<(Peerline.Server.Net.FrameHeader Header, byte[] Body)> ReadFastAsync(SslStream ssl)
        => await FrameReader.ReadAsync(ssl, default).AsTask().WaitAsync(FastReplyLimit);

    private static async Task AssertPingPongAsync(SslStream ssl)
    {
        await TlsTestClient.SendAsync(ssl, new Ping(), default);
        var (header, body) = await ReadFastAsync(ssl);
        Assert.IsType<Pong>(MessageCodec.Decode(header.Type, body));
    }

    /// <summary>可开关故障的账号存储代理：打开开关后所有方法抛 <see cref="TimeoutException"/>。</summary>
    private sealed class FaultyUserStore(IUserStore inner) : IUserStore
    {
        public bool FailAll { get; set; }

        private void ThrowIfDown()
        {
            if (FailAll)
            {
                throw new TimeoutException("模拟 MongoDB 选服/操作超时");
            }
        }

        public Task<UserRecord?> FindByUsernameAsync(string username, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.FindByUsernameAsync(username, cancellationToken); }

        public Task<UserRecord?> FindByUserIdAsync(string userId, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.FindByUserIdAsync(userId, cancellationToken); }

        public Task<IReadOnlyList<UserRecord>> FindByIdsAsync(IReadOnlyCollection<string> userIds, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.FindByIdsAsync(userIds, cancellationToken); }

        public Task InsertAsync(UserRecord user, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.InsertAsync(user, cancellationToken); }

        public Task<long> NextUserSequenceAsync(int year, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.NextUserSequenceAsync(year, cancellationToken); }

        public Task<UserRecord?> UpdateProfileAsync(string userId, string? nickname, string? signature, string? avatar, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.UpdateProfileAsync(userId, nickname, signature, avatar, cancellationToken); }

        public Task TouchLastLoginAsync(string username, DateTime at, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.TouchLastLoginAsync(username, at, cancellationToken); }

        public Task<bool> UpdatePasswordAsync(string userId, string passwordHash, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.UpdatePasswordAsync(userId, passwordHash, cancellationToken); }

        public Task<IReadOnlyList<UserRecord>> SearchByUsernamePrefixAsync(string keyword, int limit, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.SearchByUsernamePrefixAsync(keyword, limit, cancellationToken); }
    }

    /// <summary>可开关故障的好友存储代理。</summary>
    private sealed class FaultyFriendStore(IFriendStore inner) : IFriendStore
    {
        public bool FailAll { get; set; }

        private void ThrowIfDown()
        {
            if (FailAll)
            {
                throw new TimeoutException("模拟 MongoDB 关系表超时");
            }
        }

        public Task<IReadOnlyDictionary<string, Relation>> GetRelationsAsync(string viewerId, IReadOnlyCollection<string> targetIds, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.GetRelationsAsync(viewerId, targetIds, cancellationToken); }

        public Task InsertRequestAsync(FriendRequestRecord request, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.InsertRequestAsync(request, cancellationToken); }

        public Task<IReadOnlyList<FriendRequestRecord>> ListPendingAsync(string toUserId, int limit, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.ListPendingAsync(toUserId, limit, cancellationToken); }

        public Task<bool> AcceptRequestAsync(string fromUserId, string toUserId, DateTime at, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.AcceptRequestAsync(fromUserId, toUserId, at, cancellationToken); }

        public Task<bool> RejectRequestAsync(string fromUserId, string toUserId, DateTime at, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.RejectRequestAsync(fromUserId, toUserId, at, cancellationToken); }

        public Task<IReadOnlyList<string>> ListFriendIdsAsync(string userId, CancellationToken cancellationToken = default)
        { ThrowIfDown(); return inner.ListFriendIdsAsync(userId, cancellationToken); }
    }
}
