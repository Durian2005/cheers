using MongoDB.Driver;

namespace Peerline.Server.Db;

/// <summary>
/// MongoDB 连接封装：持有一个客户端，暴露服务端库与客户端库两个句柄（ADR-004 双库分置）。
/// </summary>
/// <remarks>
/// 两库之间零跨库引用，一致性由应用层保证——这里只负责给连接，不做任何查询逻辑。
/// 连接串优先取环境变量 <c>PEERLINE_MONGO</c>，缺省打本机默认端口，与
/// <c>scripts/init-db.js</c> 建出来的库对得上。
/// </remarks>
internal sealed class Database : IDisposable
{
    /// <summary>服务端库：账号、好友关系、在线目录。</summary>
    public const string ServerDbName = "im_server";

    /// <summary>客户端库：消息、会话、设置（每账号按 ownerId 隔离）。</summary>
    public const string ClientDbName = "im_client";

    /// <summary>默认连接串。只有本机开发与 CI 之外的演示会用到它。</summary>
    public const string DefaultConnectionString = "mongodb://127.0.0.1:27017";

    private readonly MongoClient _client;

    public Database(string? connectionString = null)
    {
        var cs = connectionString
            ?? Environment.GetEnvironmentVariable("PEERLINE_MONGO")
            ?? DefaultConnectionString;
        _client = new MongoClient(cs);
    }

    /// <summary>服务端库句柄。</summary>
    public IMongoDatabase ServerDb => _client.GetDatabase(ServerDbName);

    /// <summary>客户端库句柄。</summary>
    public IMongoDatabase ClientDb => _client.GetDatabase(ClientDbName);

    public void Dispose() => _client.Dispose();
}
