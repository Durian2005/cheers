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
 *   1. 客户端：saltA = SHA-256("peerline:" + username) 前 16 字节（确定性派生，不是随机数——
 *      服务端二次哈希是对整串的确定性函数，客户端每次换随机盐就永远登录不上）；
 *      PBKDF2-HMAC-SHA256(明文, saltA, 10000 次, 32B) → 拼成 `pbkdf2$10000$<盐A>$<结果>`
 *   2. 服务端：对上一步那**整串字符串**再做一次同样的 PBKDF2（盐B）→ 落库
 * 因此库里存的不是明文的哈希，而是"客户端哈希的哈希"：即使库泄露，也不能直接拿去重放登录。
 *
 * 盐A/盐B 都从 username 确定性派生（盐B 加 "peerline:stage2:" 前缀避免与盐A 同源）：
 * 脚本幂等要求每次复算结果一致，而确定性派生让"复算"不需要任何秘密，
 * 任何人拿这份脚本都能逐字节重算出这些常量——演示账号本就只有演示价值，这正是想要的性质。
 * 复算方式（node -e 与 python 各一份）见提交说明；两套实现输出逐字符一致。
 */
// 落库值：对上面整串再做一次 PBKDF2 的结果（编号改版后按 `202609001` 重算，
// 盐B 仍按 `peerline:stage2:` + 编号确定性派生，脚本才可逐字节复算）
const DEMO_PASSWORD_HASH_A =
  'pbkdf2$10000$OSyfrfhfXiAHX9qCXmbKhg==$bhu5GAK3D59wdLUJaLLtvBy2ozWsp6XhGYRFlFFf06U=';
const DEMO_PASSWORD_HASH_B =
  'pbkdf2$10000$cX5sTmR6IkjG03ZCyG0C5w==$f49GWiP4mfoAWRj2uWaNLnTYm9jTO+BCIuV6QKZIKi8=';

// 期望的客户端一段式整串（不落库，仅作对拍基准）：
// 客户端登录时用确定性盐派生出的 stage1 应与这里的值逐字符相同，
// 服务端对它二次哈希后应恰好等于上面对应的落库值——三条常量构成一条可独立验证的链。
const DEMO_STAGE1_A =
  'pbkdf2$10000$UAxq3xtjbFqsqFPcYFZiQw==$T9z6a4Vnn7nLBSB7hmznsnUn/d9o1m+CMNwiMT2nSOc=';
const DEMO_STAGE1_B =
  'pbkdf2$10000$cdwYHmZV55sj/BUYBmF3kA==$f3Mf+8MzFIbVcou02HFT2ufJOdrgL5ey3GwN4C2z8Uk=';

const DEMO_USERS = [
  {
    username: '202609001',
    nickname: '演示甲',
    signature: '离线也挡不住我发消息',
    avatar: 'a1',
    passwordHash: DEMO_PASSWORD_HASH_A,
  },
  {
    username: '202609002',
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
  // 同一对用户的**待处理**申请只能有一条：并发双击时应用层的「查完再插」会同时查到「没有」，
  // 只有唯一索引能兜住这个窗口。用 partial 是因为拒绝/同意过的历史记录要允许重复累积
  // （被拒后可以再申请，历史不该被覆盖或删除）。
  [server, 'friend_requests', { fromUserId: 1, toUserId: 1, status: 1 }, {
    unique: true,
    partialFilterExpression: { status: 'pending' },
  }],
  [server, 'online_sessions', { userId: 1 }, { unique: true }],

  // im_client
  [client, 'messages', { ownerId: 1, msgId: 1 }, { unique: true }],
  [client, 'messages', { ownerId: 1, convId: 1, ts: -1 }, {}],
  [client, 'conversations', { ownerId: 1, peerId: 1 }, { unique: true }],
  [client, 'settings', { ownerId: 1 }, { unique: true }],
  [client, 'file_cache', { ownerId: 1, fileId: 1 }, { unique: true }],
];

/**
 * 集合不存在时先建。
 *
 * `getIndexes()` 对不存在的集合会抛 `NamespaceNotFound`（"ns does not exist"），
 * 于是这个脚本在**全新机器/空库**上会挂在第一条索引上——而"首次部署"正是它
 * 最主要的用途。之前没暴露出来，只因为开发机上的集合早就存在了。
 *
 * `createCollection` 对已存在的集合抛 code 48（NamespaceExists），这是正常情况。
 */
function ensureCollection(database, name) {
  try {
    database.createCollection(name);
  } catch (err) {
    if (err.code !== 48) throw err;
  }
}

function ensureIndexes() {
  for (const [database, collection, keys, options] of INDEXES) {
    ensureCollection(database, collection);
    const coll = database.getCollection(collection);
    const wanted = JSON.stringify(keys);

    // 同 key 但选项不同的旧索引必须先生成删除：createIndex 遇到这种情况会抛
    // IndexOptionsConflict（典型场景就是把普通索引升级成 partial unique）。
    // dropIndex 只删索引结构，数据一条不动。
    const existing = coll.getIndexes().find((index) => JSON.stringify(index.key) === wanted);
    if (existing && !sameOptions(existing, options)) {
      coll.dropIndex(existing.name);
    }

    // createIndex 本身幂等：同 spec 重复调用是空操作，不会报错也不会重建
    coll.createIndex(keys, options);
  }
}

/**
 * 判断已有索引的选项是否与期望一致。
 * 只比较本项目实际用到的两项：unique 与 partialFilterExpression。
 * 其余选项（background、expireAfterSeconds）本项目未使用，不参与比较。
 */
function sameOptions(existing, options) {
  const wantedUnique = options.unique === true;
  if ((existing.unique === true) !== wantedUnique) return false;

  const wantedPartial = options.partialFilterExpression
    ? JSON.stringify(options.partialFilterExpression)
    : null;
  const existingPartial = existing.partialFilterExpression
    ? JSON.stringify(existing.partialFilterExpression)
    : null;

  return wantedPartial === existingPartial;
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

  for (const [database, collection, keys, options] of INDEXES) {
    const wanted = JSON.stringify(keys);
    const found = database
      .getCollection(collection)
      .getIndexes()
      .find((index) => JSON.stringify(index.key) === wanted);

    if (!found) {
      problems.push(`${database.getName()}.${collection} 缺少索引 ${wanted}`);
    } else if (!sameOptions(found, options)) {
      // 只查 key 不查选项的话，partial unique 迁移失败也会显示「一切正常」。
      problems.push(`${database.getName()}.${collection} 索引 ${wanted} 的选项与期望不一致`);
    }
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
