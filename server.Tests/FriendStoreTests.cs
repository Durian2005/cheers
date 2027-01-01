using MongoDB.Bson;
using MongoDB.Driver;
using Peerline.Server.Db;
using Peerline.Server.Protocol;
using Xunit;

namespace Peerline.Server.Tests;

/// <summary>
/// 好友存储真库验证：关系批量标注、搜索排序、正则转义。
/// </summary>
/// <remarks>
/// 打 Category=Integration：CI 的服务端 job 会先拉起 MongoDB 再全量跑，本地也必须跑。
/// 每条用例自建随机 userId 并在 finally 里删干净，不污染演示库。
/// </remarks>
[Trait("Category", "Integration")]
public sealed class FriendStoreTests
{
    [Fact]
    public async Task 关系标注_好友_我申请_申请我_陌生人()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        var friendships = database.ServerDb.GetCollection<FriendshipRecord>("friendships");
        var requests = database.ServerDb.GetCollection<FriendRequestRecord>("friend_requests");
        var store = new MongoFriendStore(database.ServerDb);

        var me = NewUserId();
        var friend = NewUserId();
        var outgoing = NewUserId();
        var incoming = NewUserId();
        var stranger = NewUserId();

        try
        {
            await friendships.InsertOneAsync(new FriendshipRecord
            {
                UserId = me,
                FriendId = friend,
                CreatedAt = DateTime.UtcNow,
            });
            await requests.InsertOneAsync(new FriendRequestRecord
            {
                FromUserId = me,
                ToUserId = outgoing,
                Status = FriendRequestStatus.Pending,
                CreatedAt = DateTime.UtcNow,
            });
            await requests.InsertOneAsync(new FriendRequestRecord
            {
                FromUserId = incoming,
                ToUserId = me,
                Status = FriendRequestStatus.Pending,
                CreatedAt = DateTime.UtcNow,
            });

            var relations = await store.GetRelationsAsync(me, [friend, outgoing, incoming, stranger]);

            Assert.Equal(Relation.Friend, relations[friend]);
            Assert.Equal(Relation.PendingOut, relations[outgoing]);
            Assert.Equal(Relation.PendingIn, relations[incoming]);
            Assert.Equal(Relation.None, relations[stranger]);
        }
        finally
        {
            await CleanupAsync(friendships, requests, me, friend, outgoing, incoming, stranger);
            database.Dispose();
        }
    }

    /// <summary>已处理的申请（accepted/rejected）不能再算 pending，否则界面会显示「待我处理」。</summary>
    [Fact]
    public async Task 已处理的申请不计入待处理关系()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        var friendships = database.ServerDb.GetCollection<FriendshipRecord>("friendships");
        var requests = database.ServerDb.GetCollection<FriendRequestRecord>("friend_requests");
        var store = new MongoFriendStore(database.ServerDb);

        var me = NewUserId();
        var accepted = NewUserId();
        var rejected = NewUserId();

        try
        {
            await requests.InsertOneAsync(new FriendRequestRecord
            {
                FromUserId = accepted,
                ToUserId = me,
                Status = FriendRequestStatus.Accepted,
                CreatedAt = DateTime.UtcNow,
                HandledAt = DateTime.UtcNow,
            });
            await requests.InsertOneAsync(new FriendRequestRecord
            {
                FromUserId = rejected,
                ToUserId = me,
                Status = FriendRequestStatus.Rejected,
                CreatedAt = DateTime.UtcNow,
                HandledAt = DateTime.UtcNow,
            });

            var relations = await store.GetRelationsAsync(me, [accepted, rejected]);

            Assert.Equal(Relation.None, relations[accepted]);
            Assert.Equal(Relation.None, relations[rejected]);
        }
        finally
        {
            await CleanupAsync(friendships, requests, me, accepted, rejected);
            database.Dispose();
        }
    }

    [Fact]
    public async Task 空目标列表_不查库直接返回空()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        try
        {
            var store = new MongoFriendStore(database.ServerDb);

            var relations = await store.GetRelationsAsync(NewUserId(), []);

            Assert.Empty(relations);
        }
        finally
        {
            database.Dispose();
        }
    }

    /// <summary>同一对用户的第二条待处理申请必须被唯一索引拦下——这是并发双击的最后一道闸。</summary>
    [Fact]
    public async Task 重复的待处理申请_被唯一索引拦下()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        var requests = database.ServerDb.GetCollection<FriendRequestRecord>("friend_requests");
        var store = new MongoFriendStore(database.ServerDb);

        var from = NewUserId();
        var to = NewUserId();

        try
        {
            await store.InsertRequestAsync(NewPendingRequest(from, to));

            await Assert.ThrowsAsync<DuplicateFriendRequestException>(
                () => store.InsertRequestAsync(NewPendingRequest(from, to)));
        }
        finally
        {
            await CleanupAsync(
                database.ServerDb.GetCollection<FriendshipRecord>("friendships"),
                requests,
                from,
                to);
            database.Dispose();
        }
    }

    /// <summary>
    /// 被拒之后可以重新申请：唯一索引限定 <c>status: pending</c>，
    /// 历史记录（rejected/accepted）不与新申请冲突。
    /// </summary>
    [Fact]
    public async Task 被拒后可以再申请_历史记录不阻塞()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        var requests = database.ServerDb.GetCollection<FriendRequestRecord>("friend_requests");
        var store = new MongoFriendStore(database.ServerDb);

        var from = NewUserId();
        var to = NewUserId();

        try
        {
            await requests.InsertOneAsync(new FriendRequestRecord
            {
                FromUserId = from,
                ToUserId = to,
                Status = FriendRequestStatus.Rejected,
                CreatedAt = DateTime.UtcNow.AddDays(-1),
                HandledAt = DateTime.UtcNow.AddDays(-1),
            });

            await store.InsertRequestAsync(NewPendingRequest(from, to));

            // 直接查集合而不是走存储层：这里要验的是「库里确实多了一条 pending，
            // 且旧的 rejected 还在」。按 from 过滤会同时命中两条，必须再按状态筛。
            var filter = Builders<FriendRequestRecord>.Filter.Eq(r => r.FromUserId, from)
                         & Builders<FriendRequestRecord>.Filter.Eq(r => r.Status, FriendRequestStatus.Pending);
            var pending = await requests.Find(filter).SingleAsync();
            Assert.Equal(FriendRequestStatus.Pending, pending.Status);

            // 历史记录必须留着：它是「申请过、被拒过」的唯一证据。
            var all = await requests.Find(
                Builders<FriendRequestRecord>.Filter.Eq(r => r.FromUserId, from)).ToListAsync();
            Assert.Equal(2, all.Count);
        }
        finally
        {
            await CleanupAsync(
                database.ServerDb.GetCollection<FriendshipRecord>("friendships"),
                requests,
                from,
                to);
            database.Dispose();
        }
    }

    /// <summary>精确匹配必须排在前缀匹配之前——搜完整用户名是主路径，不能靠运气排到后面。</summary>
    [Fact]
    public async Task 搜索_精确匹配排在前缀匹配之前()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        var users = database.ServerDb.GetCollection<UserRecord>("users");
        var store = new MongoUserStore(database.ServerDb);

        var suffix = Guid.NewGuid().ToString("N")[..8];
        var exact = $"s_{suffix}";
        var longer = $"s_{suffix}_x";

        try
        {
            await users.InsertManyAsync([NewUser(exact, "精确"), NewUser(longer, "更长")]);

            var results = await store.SearchByUsernamePrefixAsync(exact, 20);

            Assert.NotEmpty(results);
            Assert.Equal(exact, results[0].Username);
            Assert.Contains(results, u => u.Username == longer);
        }
        finally
        {
            await users.DeleteManyAsync(Builders<UserRecord>.Filter.In(u => u.Username, [exact, longer]));
            database.Dispose();
        }
    }

    /// <summary>关键词里的正则元字符必须按字面匹配，否则一个 "." 就能把整库搜出来。</summary>
    [Fact]
    public async Task 搜索_正则元字符按字面匹配()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        var users = database.ServerDb.GetCollection<UserRecord>("users");
        var store = new MongoUserStore(database.ServerDb);

        var suffix = Guid.NewGuid().ToString("N")[..8];
        var literal = $"a.b_{suffix}";
        var decoy = $"axb_{suffix}";

        try
        {
            await users.InsertManyAsync([NewUser(literal, "字面"), NewUser(decoy, "诱饵")]);

            var results = await store.SearchByUsernamePrefixAsync("a.b", 20);

            Assert.Contains(results, u => u.Username == literal);
            // 不转义时 `^a.b` 会连 axb 一起匹配 —— 那等于把「按名字找一个人」变成模糊搜索。
            Assert.DoesNotContain(results, u => u.Username == decoy);
        }
        finally
        {
            await users.DeleteManyAsync(Builders<UserRecord>.Filter.In(u => u.Username, [literal, decoy]));
            database.Dispose();
        }
    }

    /// <summary>同意申请：两条友谊 + 状态变更，且重复同意不会写重复关系。</summary>
    [Fact]
    public async Task 同意申请_写入双向关系并改状态()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        var friendships = database.ServerDb.GetCollection<FriendshipRecord>("friendships");
        var requests = database.ServerDb.GetCollection<FriendRequestRecord>("friend_requests");
        var store = new MongoFriendStore(database.ServerDb);

        var applicant = NewUserId();
        var me = NewUserId();

        try
        {
            await store.InsertRequestAsync(NewPendingRequest(applicant, me));

            Assert.True(await store.AcceptRequestAsync(applicant, me, DateTime.UtcNow));

            // 双向各一条：查「我的好友」只需单键索引命中。
            var both = Builders<FriendshipRecord>.Filter.In(f => f.UserId, [applicant, me]);
            Assert.Equal(2, await friendships.CountDocumentsAsync(both));

            var record = await requests
                .Find(Builders<FriendRequestRecord>.Filter.Eq(r => r.FromUserId, applicant))
                .FirstAsync();
            Assert.Equal(FriendRequestStatus.Accepted, record.Status);
            Assert.NotNull(record.HandledAt);

            // 第二次同意：申请已是 accepted，应返回 false，且不产生重复关系。
            Assert.False(await store.AcceptRequestAsync(applicant, me, DateTime.UtcNow));
            Assert.Equal(2, await friendships.CountDocumentsAsync(both));
        }
        finally
        {
            await CleanupAsync(friendships, requests, applicant, me);
            database.Dispose();
        }
    }

    /// <summary>没有申请也能「同意」的话，任何登录用户都能凭空给自己造好友——必须挡住，且不留痕迹。</summary>
    [Fact]
    public async Task 无申请时同意_返回false且不建立关系()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        var friendships = database.ServerDb.GetCollection<FriendshipRecord>("friendships");
        var requests = database.ServerDb.GetCollection<FriendRequestRecord>("friend_requests");
        var store = new MongoFriendStore(database.ServerDb);

        var stranger = NewUserId();
        var me = NewUserId();

        try
        {
            Assert.False(await store.AcceptRequestAsync(stranger, me, DateTime.UtcNow));

            var both = Builders<FriendshipRecord>.Filter.In(f => f.UserId, [stranger, me]);
            Assert.Equal(0, await friendships.CountDocumentsAsync(both));
        }
        finally
        {
            await CleanupAsync(friendships, requests, stranger, me);
            database.Dispose();
        }
    }

    [Fact]
    public async Task 拒绝申请_只改状态不建关系()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        var friendships = database.ServerDb.GetCollection<FriendshipRecord>("friendships");
        var requests = database.ServerDb.GetCollection<FriendRequestRecord>("friend_requests");
        var store = new MongoFriendStore(database.ServerDb);

        var applicant = NewUserId();
        var me = NewUserId();

        try
        {
            await store.InsertRequestAsync(NewPendingRequest(applicant, me));

            Assert.True(await store.RejectRequestAsync(applicant, me, DateTime.UtcNow));

            var record = await requests
                .Find(Builders<FriendRequestRecord>.Filter.Eq(r => r.FromUserId, applicant))
                .FirstAsync();
            Assert.Equal(FriendRequestStatus.Rejected, record.Status);

            var both = Builders<FriendshipRecord>.Filter.In(f => f.UserId, [applicant, me]);
            Assert.Equal(0, await friendships.CountDocumentsAsync(both));

            // 重复拒绝同样返回 false：条件更新只对 pending 生效。
            Assert.False(await store.RejectRequestAsync(applicant, me, DateTime.UtcNow));
        }
        finally
        {
            await CleanupAsync(friendships, requests, applicant, me);
            database.Dispose();
        }
    }

    /// <summary>待处理列表按申请时间倒序：最新的在最前，且不含已处理的。</summary>
    [Fact]
    public async Task 待处理列表_倒序且不含已处理()
    {
        var database = await MongoTestSupport.RequireMongoAsync();
        var friendships = database.ServerDb.GetCollection<FriendshipRecord>("friendships");
        var requests = database.ServerDb.GetCollection<FriendRequestRecord>("friend_requests");
        var store = new MongoFriendStore(database.ServerDb);

        var me = NewUserId();
        var older = NewUserId();
        var newer = NewUserId();
        var handled = NewUserId();
        var now = DateTime.UtcNow;

        try
        {
            await requests.InsertManyAsync(
            [
                new FriendRequestRecord
                {
                    FromUserId = older,
                    ToUserId = me,
                    Status = FriendRequestStatus.Pending,
                    CreatedAt = now.AddMinutes(-10),
                },
                new FriendRequestRecord
                {
                    FromUserId = newer,
                    ToUserId = me,
                    Status = FriendRequestStatus.Pending,
                    CreatedAt = now,
                },
                new FriendRequestRecord
                {
                    FromUserId = handled,
                    ToUserId = me,
                    Status = FriendRequestStatus.Rejected,
                    CreatedAt = now,
                    HandledAt = now,
                },
            ]);

            var list = await store.ListPendingAsync(me, 50);

            Assert.Equal(2, list.Count);
            Assert.Equal(newer, list[0].FromUserId);
            Assert.Equal(older, list[1].FromUserId);
        }
        finally
        {
            await CleanupAsync(friendships, requests, me, older, newer, handled);
            database.Dispose();
        }
    }

    private static string NewUserId() => ObjectId.GenerateNewId().ToString();

    private static FriendRequestRecord NewPendingRequest(string from, string to) => new()
    {
        FromUserId = from,
        ToUserId = to,
        Message = string.Empty,
        Status = FriendRequestStatus.Pending,
        CreatedAt = DateTime.UtcNow,
    };

    private static UserRecord NewUser(string username, string nickname) => new()
    {
        Username = username,
        Nickname = nickname,
        PasswordHash = "pbkdf2$10000$AAAA$BBBB",
        CreatedAt = DateTime.UtcNow,
    };

    private static async Task CleanupAsync(
        IMongoCollection<FriendshipRecord> friendships,
        IMongoCollection<FriendRequestRecord> requests,
        params string[] ids)
    {
        var friendshipFilter = Builders<FriendshipRecord>.Filter.In(f => f.UserId, ids)
                               | Builders<FriendshipRecord>.Filter.In(f => f.FriendId, ids);
        await friendships.DeleteManyAsync(friendshipFilter);

        var requestFilter = Builders<FriendRequestRecord>.Filter.In(r => r.FromUserId, ids)
                            | Builders<FriendRequestRecord>.Filter.In(r => r.ToUserId, ids);
        await requests.DeleteManyAsync(requestFilter);
    }
}
