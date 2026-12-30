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

    /// <summary>
    /// 选服超时：MongoDB 驱动默认 30s，远大于客户端 5s 的登录/请求超时，会让客户端先误报「网络超时」。
    /// 压到 3s 保证服务端先于客户端放弃，回明确的 1008（或关闭无错误字段的查询会话）。
    /// </summary>
    public static readonly TimeSpan ServerSelectionTimeout = TimeSpan.FromSeconds(3);

    /// <summary>TCP 连接超时同样压到 3s，避免半开地址挂到系统 TCP 超时（可达数十秒）。</summary>
    public static readonly TimeSpan ConnectTimeout = TimeSpan.FromSeconds(3);

    public Database(string? connectionString = null)
    {
        var cs = connectionString
            ?? Environment.GetEnvironmentVariable("PEERLINE_MONGO")
            ?? DefaultConnectionString;
        var settings = MongoClientSettings.FromConnectionString(cs);
        settings.ServerSelectionTimeout = ServerSelectionTimeout;
        settings.ConnectTimeout = ConnectTimeout;
        _client = new MongoClient(settings);
    }

    /// <summary>服务端库句柄。</summary>
    public IMongoDatabase ServerDb => _client.GetDatabase(ServerDbName);

    /// <summary>客户端库句柄。</summary>
    public IMongoDatabase ClientDb => _client.GetDatabase(ClientDbName);

    public void Dispose() => _client.Dispose();
}
