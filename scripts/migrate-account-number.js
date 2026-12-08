/**
 * 把改版前的账号编号 `U-2026-0001` 迁移成新形态 `202600001`。
 *
 * 为什么需要一个脚本而不是改个正则：编号是口令盐的派生输入
 * （`saltA = SHA-256("peerline:" + username)` 前 16 字节，见 data-model §5）。
 * 编号一变，盐就变，客户端算出的 stage1 也跟着变，库里那份二次哈希必然对不上。
 * 服务端只知道哈希、不知道明文，所以**只能靠明文重算**——这就是本脚本要口令的原因。
 *
 * 用法（在仓库根目录）：
 *   1. 建一个本地口令文件 `scripts/.migrate-secrets.json`（已被 .gitignore 挡住）：
 *        { "U-2026-0001": "这个账号的明文口令", "U-2026-0002": "另一个" }
 *   2. 先干跑一遍看计划（不写库）：
 *        PowerShell:  $env:MIGRATE_DRY="1"; mongosh --quiet --file scripts/migrate-account-number.js
 *        bash:        MIGRATE_DRY=1 mongosh --quiet --file scripts/migrate-account-number.js
 *   3. 确认无误后去掉 MIGRATE_DRY 再跑一次，真正落库。
 *   4. 跑完把 `.migrate-secrets.json` 删掉。
 *
 * 不支持自动处理的账号：`demo_a` 这类改版前就没有编号形态的历史账号。
 * 它们没有「年份 + 序号」可推导，需要人工决定新号（脚本会列出来并跳过）。
 */

const fs = require('fs');
const path = require('path');
const crypto = require('crypto');

const DB_NAME = 'im_server';
const COLLECTION = 'users';

// 与客户端 `auth.rs` 的 PBKDF2_ITERATIONS / SALT_PREFIX、服务端 PasswordHasher 逐字一致。
const ITERATIONS = 10000;
const SALT_PREFIX = 'peerline:';
const SALT_LEN = 16;
const HASH_LEN = 32;

const LEGACY = /^U-(\d{4})-(\d{4,})$/;
const DRY = String(process.env.MIGRATE_DRY || '') === '1';
const SECRETS_PATH = path.join(process.cwd(), 'scripts', '.migrate-secrets.json');

const b64 = (buf) => Buffer.from(buf).toString('base64');

/** 客户端 stage1：确定性盐 + PBKDF2。格式必须与 auth.rs 生成的一模一样，差一个字段就对不上。 */
function deriveStage1(username, password) {
  const salt = crypto.createHash('sha256').update(SALT_PREFIX + username, 'utf8').digest().subarray(0, SALT_LEN);
  const dk = crypto.pbkdf2Sync(Buffer.from(password, 'utf8'), salt, ITERATIONS, HASH_LEN, 'sha256');
  return `pbkdf2$${ITERATIONS}$${b64(salt)}$${b64(dk)}`;
}

/** 服务端二次哈希：随机盐 + 对 stage1 **整串**做 PBKDF2（含 `pbkdf2$…` 前缀）。 */
function secondHash(stage1) {
  const salt = crypto.randomBytes(SALT_LEN);
  const dk = crypto.pbkdf2Sync(Buffer.from(stage1, 'utf8'), salt, ITERATIONS, HASH_LEN, 'sha256');
  return `pbkdf2$${ITERATIONS}$${b64(salt)}$${b64(dk)}`;
}

if (!fs.existsSync(SECRETS_PATH)) {
  print(`缺少口令文件：${SECRETS_PATH}`);
  print('内容形如 { "U-2026-0001": "明文口令" }，跑完请删除。');
  quit(1);
}

const secrets = JSON.parse(fs.readFileSync(SECRETS_PATH, 'utf8'));
const users = db.getSiblingDB(DB_NAME).getCollection(COLLECTION);
const all = users.find({}, { username: 1 }).toArray();

print(`模式：${DRY ? '干跑（不写库）' : '实际迁移'}`);
print(`库里共 ${all.length} 个账号`);

let migrated = 0;
let skipped = 0;
let failed = 0;

for (const doc of all) {
  const oldName = doc.username;
  const match = LEGACY.exec(oldName || '');
  if (!match) {
    print(`  跳过 ${oldName}：不是改版前的编号形态（需要人工指定新号）`);
    skipped++;
    continue;
  }

  const year = match[1];
  const seq = match[2];
  const newName = `${year}${seq.padStart(5, '0')}`;

  const password = secrets[oldName];
  if (!password) {
    print(`  失败 ${oldName}：口令文件里没有这个账号`);
    failed++;
    continue;
  }

  if (users.findOne({ username: newName, _id: { $ne: doc._id } }, { _id: 1 })) {
    print(`  失败 ${oldName} -> ${newName}：目标编号已被占用`);
    failed++;
    continue;
  }

  const stage1 = deriveStage1(newName, password);
  const hash = secondHash(stage1);

  if (DRY) {
    print(`  计划 ${oldName} -> ${newName}（stage1 已重算，落库哈希已重新生成）`);
  } else {
    users.updateOne({ _id: doc._id }, { $set: { username: newName, passwordHash: hash } });
    print(`  迁移 ${oldName} -> ${newName}`);
  }
  migrated++;
}

print('');
print(`结果：迁移 ${migrated}，跳过 ${skipped}，失败 ${failed}`);
if (DRY && migrated > 0) {
  print('这是干跑。去掉 MIGRATE_DRY 再跑一次才会真正写库。');
}
if (!DRY && migrated > 0) {
  print('迁移完成：请用**新编号 + 原口令**登录验证，然后删除 scripts/.migrate-secrets.json。');
}
