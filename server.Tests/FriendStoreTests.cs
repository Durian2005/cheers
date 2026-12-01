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
/// 打 Category=Integration（CI 无 Mongo，按 filter 排除；本地验收必跑）。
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

    private static string NewUserId() => ObjectId.GenerateNewId().ToString();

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
