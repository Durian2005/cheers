# 数据模型

> MongoDB 8.x。两个库、零跨库引用，一致性由应用层保证。

## 1. 库与集合总览

| 库 | 集合 | 作用 |
|---|---|---|
| `im_server` | `users` | 账号与凭据 |
| | `counters` | 账号编号的自增计数器（按年分段） |
| | `friendships` | 好友关系（**双向各一条**） |
| | `friend_requests` | 好友申请与处理状态 |
| | `online_sessions` | 在线目录（内存为主，落库仅用于重启恢复） |
| `im_client` | `messages` | 聊天消息 |
| | `conversations` | 会话摘要（列表页直接读它，不扫 `messages`） |
| | `settings` | 客户端配置 |
| | `file_cache` | 文件传输索引 |

**为什么好友关系存两条**：查"我的好友"只需一次单键索引命中，不必用 `$or` 同时匹配两个字段
（那会退化成两次索引扫描再合并）。代价是建立关系时写两条，服务端用一次 `bulk_write` 保证原子性。

**索引由谁建**：`im_server` 的索引定义在 `server/Db/MongoSchema.cs`，服务端启动时（以及 MongoDB
从不可达恢复时）幂等对齐，集成测试探活时也走同一份定义——不依赖有人先跑过 `scripts/init-db.js`。
`scripts/init-db.js` 仍负责演示账号播种、`im_client` 索引与全量索引自检；两处索引定义须保持一致。

## 2. `im_server`

### 2.1 `users`

| 字段 | 类型 | 必填 | 约束 | 说明 |
|---|---|---|---|---|
| `_id` | ObjectId | 是 | 主键 | — |
| `username` | string | 是 | 唯一，`YYYYNNNNN`（四位年 + 五位序号） | 账号编号，**由服务端分配**，是登录名。存量账号可能仍是改版前的 `U-YYYY-NNNN` 形态（迁移前），两种形态都能登录 |
| `passwordHash` | string | 是 | — | `pbkdf2$<iter>$<salt_b64>$<hash_b64>` |
| `nickname` | string | 是 | 1–24 字符 | 显示名 |
| `avatar` | string | 否 | `a1`…`a12`，或 `data:image/{jpeg,png,webp};base64,…` 且 ≤ 48 KB | 内置头像 id，或自定义头像的内嵌图片（protocol §3.3） |
| `signature` | string | 否 | ≤ 60 字符 | 个性签名 |
| `createdAt` | Date | 是 | — | — |
| `lastLoginAt` | Date | 否 | — | — |

索引：`{username: 1}` unique。

**编号分配（`counters`）**：注册前客户端先发 `ALLOC_ACCOUNT(72)` 取号（protocol §3.3）。
计数器文档形如 `{_id: "userSeq:2026", seq: 42}`，服务端用
`findOneAndUpdate({_id}, {$inc: {seq: 1}}, {upsert: true, returnDocument: "after"})` 取号，
**不是"查 count 再 +1"**：并发注册时后者会让两个人拿到同一个号，而唯一索引一旦冲突，
失败的请求已经算过 stage1、也占掉了一次往返，只能整体重试。

- 序号**按年重置**：`_id` 里带年份，2027 年第一个账号是 `202700001`。
- 号不等于账号：取号后昵称校验失败或用户关窗，该号作废（跳号）。编号只保证唯一，不保证连续。
- `username` 是 `YYYYNNNNN`（四位年 + 五位序号，如 `202600001`）；改版前的 `U-YYYY-NNNN`
  仍留在未迁移的存量账号里，归一化只对**那种旧形态**转大写，所以两种形态都能登录。
- 昵称**不唯一**、可随时改，因此不能当登录名（FR-A1 已收敛为"编号登录"）。
- `scripts/init-db.js` 预置的 `202609001` / `202609002` 用新编号形态，序号落在 9 万段
  （避开正常分配从 00001 递增的区间）；编号改版前它们是 `demo_a` / `demo_b`，已随迁移换号。
  只为本地演示与哈希常量对拍保留，登录路径与真实账号完全一致。

### 2.2 `friendships`

| 字段 | 类型 | 必填 | 说明 |
|---|---|---|---|
| `_id` | ObjectId | 是 | — |
| `userId` | string | 是 | 归属方 |
| `friendId` | string | 是 | 对方 |
| `remark` | string | 否 | 备注名 |
| `createdAt` | Date | 是 | — |

索引：`{userId: 1, friendId: 1}` unique。

### 2.3 `friend_requests`

| 字段 | 类型 | 说明 |
|---|---|---|
| `fromUserId` / `toUserId` | string | 方向 |
| `message` | string | 验证消息，≤ 100 字符 |
| `status` | string | `pending` / `accepted` / `rejected` |
| `createdAt` / `handledAt` | Date | — |

索引：

| 索引 | 选项 | 用途 |
|---|---|---|
| `{toUserId: 1, status: 1}` | — | 拉「待我处理」列表 |
| `{fromUserId: 1, toUserId: 1, status: 1}` | **unique**，`partialFilterExpression: {status: "pending"}` | 同一对用户的**待处理**申请只能一条 |

为什么是 partial unique：应用层「查完再插」挡住正常路径（连点两次按钮），
但两个并发请求可能同时查到「没有」然后都插进去——只有唯一索引能兜住这个窗口。
限定 `status: "pending"` 是因为被拒/同意后的历史记录要允许重复累积：
同一个用户可以再次申请，历史不该被覆盖或删除。

### 2.4 `online_sessions`

`{userId, ip, port, loginAt, lastSeen}`，`{userId: 1}` unique。
运行时真源是服务端进程内的并发字典（C# `ConcurrentDictionary<string, Endpoint>`）；此集合只在启动时用于恢复，
且重启后 IP 可能已变，实际用途是审计与调试。

## 3. `im_client`

### 3.1 `messages`

| 字段 | 类型 | 必填 | 说明 |
|---|---|---|---|
| `_id` | ObjectId | 是 | — |
| `ownerId` | string | 是 | 本机当前账号，支持同机多账号 |
| `convId` | string | 是 | 对方 `userId`（会话标识） |
| `msgId` | string | 是 | UUID v4，幂等键 |
| `direction` | string | 是 | `out` / `in` |
| `type` | string | 是 | `text` / `file` / `image` |
| `content` | string | 否 | 文本内容（`type=text` 必填）；**闪照文字为空**，密文放 `enc.cipher` |
| `fileMeta` | object | 否 | 文件消息元数据，字段见下表 |
| `ts` | Date | 是 | 消息时间（毫秒精度） |
| `status` | string | 是 | `sending` / `queued` / `sent` / `delivered` / `failed` / `read` / `burned` |
| `burn` | bool | 是 | 闪照标记，默认 `false` |
| `burnedAt` | Date | 否 | 焚毁时间；非空即已焚毁，此后 `content` 与 `fileMeta.localPath` 一律清空 |
| `revealSec` | int | 否 | 闪照揭开时长（秒），仅 `burn=true && type=text` |
| `enc` | object | 否 | `{alg, cipher?, key, iv, len}`；文字闪照的密文在 `cipher`（Base64），图片闪照没有 `cipher`（密文在磁盘 `.burn`）；`len` 是明文字符数，**只用于遮罩铺块** |
| `deleted` | bool | 是 | 软删除，默认 `false` |

索引：
- `{ownerId: 1, msgId: 1}` unique（去重）
- `{ownerId: 1, convId: 1, ts: -1}`（分页拉历史）

#### `fileMeta` 字段

| 字段 | 类型 | 说明 |
|---|---|---|
| `name` | string | **净化后**的文件名：去路径分隔符与 `..`、去控制字符、≤ 120 字符 |
| `size` | int | 字节数，≤ 200 MB |
| `sha256` | string | 原始文件哈希（小写 hex）；闪照图片按**明文**计算 |
| `chunkSize` | int | 固定 `65536` |
| `fileId` | int | `FILE_CHUNK` 的归属键，进程内唯一（协议里是 u32） |
| `state` | string | `offered` / `accepted` / `transferring` / `done` / `failed` / `canceled` / `rejected` |
| `reason` | string | `state=failed/canceled` 时的原因码，对齐 `protocol.md` §4.3 的 `reason` 枚举 |
| `transferred` | int | 已传字节数，用于重启后的进度显示（不追求精确到块） |
| `localPath` | string | 本地路径；闪照图片指向密文 `<sha256前16>.burn` |

> `status` 只往右走：`delivered` 收到对方 `READ(24)` 回执后升级为 `read`（protocol §4.5）；
> `failed` / `queued` / `sending` / `burned` 不参与升级。`read` 只表示对方看过本端发出的消息，
> 不影响对方发来的消息（`direction=in` 恒为 `delivered`）。

**为什么 `state` 不并进 `status`**：`status` 回答"这条消息有没有送到对方"，
`state` 回答"这份文件传到哪一步了"。合并会让所有既有 `status` 渲染逻辑（气泡四态、补发、未读）
都要重新理解一遍文件语义，而它们与文件无关。

> `convId` 存对方 `userId` 而非"两个 userId 拼的字符串"：单账号视角下天然唯一，且便于按人查。

### 3.2 `conversations`

`{ownerId, peerId, lastMsgAt, lastPreview, unread, pinned}`，索引 `{ownerId: 1, peerId: 1}` unique。
`lastPreview` 冗余最后一条消息摘要（文件类型存 `[文件] name`），避免列表页扫 `messages`。

### 3.3 `settings`

`{ownerId, theme, fontSize, wallpaper, soundOn, sendKey}`，`{ownerId: 1}` unique。

| 字段 | 类型 | 缺省 | 取值 |
|---|---|---|---|
| `theme` | string | `dark` | `dark` / `light` |
| `fontSize` | int | `13` | 12–20 |
| `wallpaper` | string | `plain` | `plain` / `grid` / `tint`（3 种内置聊天背景） |
| `soundOn` | bool | `true` | 新消息提示音开关 |
| `sendKey` | string | `Enter` | `Enter` / `Ctrl+Enter` |

缺省值**只在客户端 Rust 侧定义一份**，前端拿到什么渲染什么。两份默认值必然漂移，
症状是"清库之后界面样式和设置页显示不一致"，而这种问题很难归因到默认值。

### 3.4 `file_cache`

`{ownerId, fileId, name, size, sha256, localPath, direction, state, ts}`，
索引 `{ownerId: 1, fileId: 1}` unique。

`localPath` 指向 `%LOCALAPPDATA%\PeerLineData\profiles\<profile>\files\<sha256前16>\<净化文件名>`，
同名文件靠 `sha256` 目录隔离。闪照图片的 `localPath` 指向 `<sha256前16>.burn`（**密文**），
`state=done` 也不代表磁盘上有明文 —— 这是 FR-B6 的硬要求。

**闪照的落库形态（T4.7/T4.8）**，三条约定值得单独写下来：

1. 文字闪照：`content` 为空串，密文放 `enc.cipher`，`enc.len` 记明文字符数。
   遮罩要按字符数铺 `█`，而 `content` 必须为空——没有别处能拿到这个长度。
2. 图片闪照：`enc.cipher` 为空，密文在磁盘 `<sha256前16>.burn`，`enc` 只留 key/iv。
   `sha256` 算的是**明文**（接收方逐块解密后 `update`），不是密文。
3. 焚毁时先改库（`burnedAt` + `status=burned` + `content=""`），**`enc` 与 `localPath` 先留着**，
   删文件成功后再 `$unset`。反过来的话，"文件被占用删不掉"就再也没有线索去重试了
   （protocol §8.4 那条"下次启动重试"靠的就是这两个字段还在）。

## 4. 一致性约定

| 场景 | 约定 |
|---|---|
| 发消息 | 先落库（`status=sending`）→ 发帧 → 收 `ACK` 改 `delivered`；超时 10s 改 `failed` 并允许重发 |
| 收消息 | 按 `(ownerId, msgId)` 去重 → 落库 → 更新 `conversations` 摘要 → 回 `ACK` |
| 加好友通过 | 服务端在一个 `bulk_write` 里写两条 `friendships` + 更新申请状态 |
| 未读数 | 收到消息时 `unread += 1`，进入会话时清零（不做"已读回执"以外的同步） |
| 发文件 | 先落库（`status=sending`、`fileMeta.state=offered`）→ 发 `FILE_OFFER` → 收 `FILE_ACCEPT` → 逐块发 → `FILE_DONE`；对方拒绝改 `rejected`，超时/断连改 `failed` |
| 收文件 | 收到 `FILE_OFFER` 就落一条消息（`status=delivered`、`state=offered`）→ 用户点接收 → 写 `.part` → `FILE_DONE` 校验通过才改名并置 `done` |
| 校验失败 | 删 `.part`、`state=failed`、`reason=sha256_mismatch`、回 `FILE_ERROR`；**不留半截文件** |
| 取消传输 | 双方各自把 `state` 置 `canceled` 并清理 `.part`；发送方与接收方都要清（谁取消都要清） |
| 设置写入 | 改动即写库（无"保存"按钮）；写失败回滚界面并内联提示，不静默 |
| 闪照焚毁 | 置 `burnedAt` + `status=burned` + 清空 `content`/`localPath` + 删磁盘密文；三步在同一事务性流程里，失败则下次启动重试 |
| 闪照重传 | `burnedAt` 非空时收到同 `msgId`：只回 `ACK`，不改任何字段 |
| 删除会话 | 只删 `conversations` 与本地 `messages` 的 `deleted=true`，不通知对方 |

## 5. 密码处理

1. 客户端用 `PBKDF2-HMAC-SHA256`（迭代 10 000 次、**16 字节确定性盐**、32 字节派生）生成
   `passwordHash` 后传输 —— 明文口令不出本机。
   **盐不是随机数**：`salt = SHA-256("peerline:" + username)` 的前 16 字节。
   为什么必须确定性：服务端第二次哈希是对收到的**整串**做确定性 PBKDF2（见下条），
   若客户端每次登录换随机盐，整串每次都不同，二次哈希永远对不上落库值——任何人都无法登录。
   确定性派生让同一 `(username, password)` 每次产出同一整串，且换机器登录不受影响。
   盐不需要保密，只需要每账号不同：username 的唯一性由唯一索引保证。
   **注意这条与"编号由服务端分配"的耦合**：客户端在注册时必须先拿到编号才能算 stage1，
   所以注册是 `ALLOC_ACCOUNT(72)` → 客户端派生 → `REGISTER(4)` 两步（protocol §3.3）。
   把盐改成随机、或改成依赖昵称，都会让"号码由服务端给"这件事做不成（昵称允许重名且可改）。
2. 服务端对收到的 `passwordHash` **再做一次**同算法哈希后落库 —— 即使数据库泄露也无法直接重放登录。
   第二次哈希的输入是收到的**整串**（含 `pbkdf2$<iter>$<salt>$<hash>` 前缀）的 UTF-8 字节，
   不是其中的 `hash` 段：这样落库值与传输值不是同一个东西，拿到库也换不到登录态。
   落库格式与 §2.1 一致：`pbkdf2$<iter>$<salt_b64>$<hash_b64>`（盐 16 字节、派生 32 字节）。
3. 日志中禁止出现任何 `passwordHash` / `token` 原文。

> 演示账号的固定哈希（口令 `Demo#2026`）在 `scripts/init-db.js` 里，盐由 username 确定性派生（同第 1 条规则）以保证脚本幂等；
> Node 与 Python 两种实现复算结果一致。
