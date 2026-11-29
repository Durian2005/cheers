/**
 * PeerLine 本地数据库初始化。
 *
 * 用法：
 *   mongosh --file scripts/init-db.js
 *
 * 幂等：可以反复执行。只做两件事——确保索引存在、确保两个演示账号存在；
 * 不删数据、不覆盖已有账号的字段（重复运行时用 $setOnInsert，已有文档一个字段都不动）。
 *
 * 为什么一个脚本管两个库：`im_server` 与 `im_client` 同机同实例，初始化时一起建完，
 * 免得新人漏掉客户端那半边索引，等 M3 分页查历史时才发现慢查询。
 * 两个库之间仍然零跨库引用（ADR-004），脚本只是把两条初始化命令合在一处。
 */

const SERVER_DB = 'im_server';
const CLIENT_DB = 'im_client';

const server = db.getSiblingDB(SERVER_DB);
const client = db.getSiblingDB(CLIENT_DB);

/**
 * 演示账号的口令是 `Demo#2026`，**仅用于本地演示**。
 * 生产/真实使用不需要也不应该保留这两个账号。
 *
 * passwordHash 的算法（docs/data-model.md §5）：
 *   1. 客户端：PBKDF2-HMAC-SHA256(明文, 盐A, 10000 次, 32B) → 拼成 `pbkdf2$10000$<盐A>$<结果>`
 *   2. 服务端：对上一步那**整串字符串**再做一次同样的 PBKDF2（盐B）→ 落库
 * 因此库里存的不是明文的哈希，而是"客户端哈希的哈希"：即使库泄露，也不能直接拿去重放登录。
 *
 * 这两个盐是写死的常量而不是随机生成：脚本必须幂等，每次跑出来的 passwordHash 要一模一样，
 * 否则重复执行会把演示账号的凭据改掉，M1 联调时就会莫名其妙登录失败。
 * 复算方式（node -e ...）见提交说明；Python/Node 两种实现算出的值一致。
 */
const DEMO_PASSWORD_HASH_A =
  'pbkdf2$10000$cGVlcmxpbmUtc3RvcmUtMQ==$BwSpAqYGofU+PT5AYzsu82KkZfMiWpqyYxLbeNvrbys=';
const DEMO_PASSWORD_HASH_B =
  'pbkdf2$10000$cGVlcmxpbmUtc3RvcmUtMg==$BWhFFFXPF6Ta3mouU+I5bESIQ2v0lbuzpdTvuGle2Vo=';

const DEMO_USERS = [
  {
    username: 'demo_a',
    nickname: '演示甲',
    signature: '离线也挡不住我发消息',
    avatar: 'a1',
    passwordHash: DEMO_PASSWORD_HASH_A,
  },
  {
    username: 'demo_b',
    nickname: '演示乙',
    signature: '服务端看不见我们聊什么',
    avatar: 'a2',
    passwordHash: DEMO_PASSWORD_HASH_B,
  },
];

/**
 * 索引清单，逐条对应 docs/data-model.md。
 * 顺序与文档一致：以后加集合时，先改文档再来这里加一行。
 */
const INDEXES = [
  // im_server
  [server, 'users', { username: 1 }, { unique: true }],
  [server, 'friendships', { userId: 1, friendId: 1 }, { unique: true }],
  [server, 'friend_requests', { toUserId: 1, status: 1 }, {}],
  [server, 'friend_requests', { fromUserId: 1, toUserId: 1, status: 1 }, {}],
  [server, 'online_sessions', { userId: 1 }, { unique: true }],

  // im_client
  [client, 'messages', { ownerId: 1, msgId: 1 }, { unique: true }],
  [client, 'messages', { ownerId: 1, convId: 1, ts: -1 }, {}],
  [client, 'conversations', { ownerId: 1, peerId: 1 }, { unique: true }],
  [client, 'settings', { ownerId: 1 }, { unique: true }],
  [client, 'file_cache', { ownerId: 1, fileId: 1 }, { unique: true }],
];

function ensureIndexes() {
  for (const [database, collection, keys, options] of INDEXES) {
    // createIndex 本身幂等：同 spec 重复调用是空操作，不会报错也不会重建
    database.getCollection(collection).createIndex(keys, options);
  }
}

function seedDemoUsers() {
  let inserted = 0;

  for (const user of DEMO_USERS) {
    const result = server.getCollection('users').updateOne(
      { username: user.username },
      {
        // $setOnInsert 而不是 $set：重复执行时不要把 nickname/头像改回去，
        // 也别把 createdAt 刷成新的——演示账号也是账号，用户改过的资料应该留住
        $setOnInsert: { ...user, createdAt: new Date() },
      },
      { upsert: true },
    );

    if (result.upsertedCount > 0) inserted += 1;
  }

  return inserted;
}

/** 收尾自检：索引真的在，演示账号真的能查到。查不到就让脚本以非零码结束。 */
function verify() {
  const problems = [];

  for (const [database, collection, keys] of INDEXES) {
    const wanted = JSON.stringify(keys);
    const found = database
      .getCollection(collection)
      .getIndexes()
      .some((index) => JSON.stringify(index.key) === wanted);

    if (!found) problems.push(`${database.getName()}.${collection} 缺少索引 ${wanted}`);
  }

  for (const user of DEMO_USERS) {
    const count = server.getCollection('users').countDocuments({ username: user.username });
    if (count !== 1) problems.push(`演示账号 ${user.username} 的文档数应为 1，实际 ${count}`);
  }

  if (problems.length > 0) {
    throw new Error(`[init-db] 自检失败：\n  - ${problems.join('\n  - ')}`);
  }
}

ensureIndexes();
const inserted = seedDemoUsers();
verify();

print(`[init-db] 索引 ${INDEXES.length} 条已就绪（${SERVER_DB} / ${CLIENT_DB}）`);
print(`[init-db] 演示账号：新增 ${inserted} 个，已存在 ${DEMO_USERS.length - inserted} 个`);
print('[init-db] 演示口令仅本地使用：Demo#2026');
