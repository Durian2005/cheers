using MongoDB.Bson;
using MongoDB.Bson.Serialization.Attributes;
using MongoDB.Driver;

namespace Peerline.Server.Db;

/// <summary>唯一性冲突：注册撞 <c>username</c> 唯一索引（E11000）时由存储层抛出。</summary>
/// <remarks>
/// 查重靠查询、兜底靠索引——两个并发注册同名账号时，只有唯一索引能保证只成功一个，
/// 处理器捕获本异常后应回 1002。
/// </remarks>
public sealed class UsernameTakenException(string username)
    : Exception($"用户名已被占用：{username}");

/// <summary>
/// 账号文档，结构与 <c>docs/data-model.md</c> §2.1 一致，字段名用 <see cref="BsonElementAttribute"/>
/// 映射为文档里的蛇形名——C# 属性保持 PascalCase，不迁就存储格式。
/// </summary>
internal sealed class UserRecord
{
    /// <summary>文档主键；对外暴露时以 24 位十六进制字符串作为 userId（见 M1.md §〇）。</summary>
    [BsonId]
    public ObjectId Id { get; set; }

    /// <summary>登录名，唯一索引约束。</summary>
    [BsonElement("username")]
    public string Username { get; set; } = string.Empty;

    /// <summary>两段式哈希的落库串（服务端二次哈希结果），永不进日志。</summary>
    [BsonElement("passwordHash")]
    public string PasswordHash { get; set; } = string.Empty;

    /// <summary>显示名。</summary>
    [BsonElement("nickname")]
    public string Nickname { get; set; } = string.Empty;

    /// <summary>内置头像 id（a1…a12）或 f:&lt;fileId&gt;，注册阶段恒为空。</summary>
    [BsonElement("avatar")]
    public string? Avatar { get; set; }

    /// <summary>个性签名，注册阶段恒为空。</summary>
    [BsonElement("signature")]
    public string? Signature { get; set; }

    /// <summary>注册时间（UTC）。</summary>
    [BsonElement("createdAt")]
    public DateTime CreatedAt { get; set; }

    /// <summary>最近一次登录时间（UTC），登录成功时刷新。</summary>
    [BsonElement("lastLoginAt")]
    public DateTime? LastLoginAt { get; set; }

    /// <summary>userId 的对外形态：24 位小写十六进制字符串。</summary>
    public string UserId => Id.ToString();
}

/// <summary>账号存取接口。处理器只依赖它，单测用内存 fake，不碰真库。</summary>
internal interface IUserStore
{
    /// <summary>按用户名查账号；不存在返回 null。调用方不得据此区分「不存在」与「密码错」（FR-A2）。</summary>
    Task<UserRecord?> FindByUsernameAsync(string username, CancellationToken cancellationToken = default);

    /// <summary>插入新账号。撞唯一索引抛 <see cref="UsernameTakenException"/>。</summary>
    Task InsertAsync(UserRecord user, CancellationToken cancellationToken = default);

    /// <summary>登录成功后刷新 <c>lastLoginAt</c>。失败只记日志不抛——时间戳不比登录本身重要。</summary>
    Task TouchLastLoginAsync(string username, DateTime at, CancellationToken cancellationToken = default);
}

/// <summary><see cref="IUserStore"/> 的 MongoDB 实现。</summary>
internal sealed class MongoUserStore(IMongoDatabase database) : IUserStore
{
    private readonly IMongoCollection<UserRecord> _users = database.GetCollection<UserRecord>("users");

    public async Task<UserRecord?> FindByUsernameAsync(string username, CancellationToken cancellationToken = default)
    {
        var filter = Builders<UserRecord>.Filter.Eq(u => u.Username, username);
        return await _users.Find(filter).FirstOrDefaultAsync(cancellationToken).ConfigureAwait(false);
    }

    public async Task InsertAsync(UserRecord user, CancellationToken cancellationToken = default)
    {
        try
        {
            // Id 留空由驱动分配；调用方负责其余字段的合法性（格式校验是处理器的职责）。
            await _users.InsertOneAsync(user, cancellationToken: cancellationToken).ConfigureAwait(false);
        }
        catch (MongoWriteException ex) when (ex.WriteError.Code == 11000)
        {
            // 并发注册同名账号的竞态只能在这里兜住：查询查重永远可能两个都看到「不存在」。
            throw new UsernameTakenException(user.Username);
        }
    }

    public async Task TouchLastLoginAsync(string username, DateTime at, CancellationToken cancellationToken = default)
    {
        var filter = Builders<UserRecord>.Filter.Eq(u => u.Username, username);
        var update = Builders<UserRecord>.Update.Set(u => u.LastLoginAt, at);
        await _users.UpdateOneAsync(filter, update, cancellationToken: cancellationToken).ConfigureAwait(false);
    }
}
