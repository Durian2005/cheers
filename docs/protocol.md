# 应用层协议（wire format）

> 本文是**唯一的协议真源**。改协议：先改本文 → 加 `docs/protocol/fixtures/` 样本 →
> 改 `shared/peerline-protocol`（Rust）→ 改 `server/Protocol`（C#）→ 最后改两侧使用点。
> 版本：`v1`。实现见 `shared/peerline-protocol/src/frame.rs` 与 `server/Net/FrameReader.cs`。

## 1. 为什么手写帧而不是 WebSocket / gRPC

TCP 是字节流，没有消息边界。本项目要处理的核心问题就是**定界**：粘包、半包、超长包。
这正是 TCP 编程的基本功，所以帧编解码由项目自己实现（两侧各约 100 行），不引入 RPC 框架。

## 2. 帧结构

```
 0        4      5      6        8                         8+n
 +--------+------+------+--------+--------------------------+
 | len:u32| ver:u8| type:u8| flags:u16 |      payload         |
 +--------+------+------+--------+--------------------------+
   ← 8 字节固定头，全部大端序 →
```

| 偏移 | 长度 | 字段 | 说明 |
|---|---|---|---|
| 0 | 4 | `body_len` | 负载字节数，**不含头**；上限 `8 MiB` |
| 4 | 1 | `ver` | 协议版本，当前 `1` |
| 5 | 1 | `type` | 消息类型（见 §3、§4） |
| 6 | 2 | `flags` | 预留，当前恒 `0` |
| 8 | n | `payload` | 控制帧：JSON（UTF-8）；文件块：裸二进制 |

### 2.1 读帧算法（防粘包/半包）

```
loop:
  header ← read_exact(8)          # 不足 8 字节则继续等待
  if header.ver != 1        → 断开（版本不兼容）
  if header.body_len == 0   → 允许（纯信号帧）
  if header.body_len > 8MiB → 断开（防内存耗尽）
  body ← read_exact(body_len)     # 必须读满，不能读多少算多少
  dispatch(type, body)
```

`body_len = 0` 是合法的空负载，语义等价于 `{}`：只有 `FRIEND_LIST_REQ(7)`、`PING(18)`、`PONG(19)`
这类纯信号帧会这样发。两侧解码器都必须把「零字节」按空对象处理，否则对端发 `{}` 能通、发零字节就断。

### 2.2 写帧约定

一次 `write_all` 写完整帧（头 + 负载拼在同一个缓冲区），避免头与体分两次发导致小包。
高并发写必须串行化（每连接一个写 task + `mpsc`）。

### 2.3 边界与错误

| 情况 | 处理 |
|---|---|
| `body_len` 超限 | 记日志 → 关闭连接。不尝试丢弃继续读（流已不可信） |
| JSON 解析失败 | 记 `warn` → 丢弃该帧，连接保留。**协议不设通用 ERROR 帧**（旧端无法识别），错误只能通过具体消息的 `code` 字段回传 |
| 未知 `type` | 丢弃并记 `warn`，不 panic（向前兼容） |
| 读超时 | 控制通道：90s 无任何帧则发 `PING`，两次无 `PONG` 判掉线；P2P 通道：无心跳帧，靠 90s 读超时与 TCP 断开判定 |

## 3. 控制通道（客户端 ↔ 服务端，type 1–19）

| type | 方向 | 名称 | payload |
|---|---|---|---|
| 1 | C→S | `LOGIN` | `{username, passwordHash}` |
| 2 | S→C | `LOGIN_OK` | `{userId, token, nickname, avatar}` |
| 3 | S→C | `LOGIN_ERR` | `{code, message}` |
| 4 | C→S | `REGISTER` | `{username, passwordHash, nickname}` |
| 5 | S→C | `REGISTER_RESULT` | `{ok, code, message}` |
| 6 | C→S | `ENDPOINT` | `{listenPort, lanIp, certFingerprint}` |
| 7 | C→S | `FRIEND_LIST_REQ` | `{}` |
| 8 | S→C | `FRIEND_LIST` | `{items:[{userId,nickname,avatar,signature,online}]}` |
| 9 | C→S | `FRIEND_SEARCH` | `{keyword}` |
| 10 | S→C | `FRIEND_SEARCH_RESULT` | `{items:[{userId,nickname,avatar,relation}]}` |
| 11 | C→S | `FRIEND_ADD` | `{toUserId, message}` |
| 12 | S→C | `FRIEND_REQ` | `{fromUserId, nickname, message}` |
| 13 | C→S | `FRIEND_ACCEPT` | `{fromUserId}` |
| 14 | S→C | `FRIEND_ADDED` | `{friend:{userId,nickname,avatar}}` |
| 15 | S→C | `PRESENCE` | `{userId, online}` |
| 16 | C→S | `PEER_QUERY` | `{userId}` |
| 17 | S→C | `PEER_ENDPOINT` | `{userId, ip, port, online, certFingerprint}` |
| 18 | C→S | `PING` | `{}` |
| 19 | S→C | `PONG` | `{}` |

`relation` 取值：`none` / `friend` / `pending_out` / `pending_in`。

### 3.1 控制扩展段（type 60–69，好友域）

1–19 已连续占满，20–49 是 P2P，50–59 已由 §3.2 用于 P2P 被动方身份反查，
因此好友阶段的补充帧占用 **60–69**。它们与控制段 1–19 同跑在一条 TLS 连接上，
帧结构（§2）与演进规则（§6）完全一致，只是编号分段。

| type | 方向 | 名称 | payload | 为什么需要 |
|---|---|---|---|---|
| 60 | C→S | `FRIEND_PENDING_REQ` | `{}` | `FRIEND_REQ(12)` 只在对方在线时推送，离线期间到达的申请没有获取途径 |
| 61 | S→C | `FRIEND_PENDING` | `{items:[{fromUserId,nickname,avatar,signature,message,ts}]}` | 待处理列表 + 红点数量 |
| 62 | S→C | `FRIEND_ADD_RESULT` | `{ok, code?, message?}` | 申请方需要知道成功还是被拒（不存在/已是好友/重复申请） |
| 63 | S→C | `FRIEND_ACCEPT_RESULT` | `{ok, code?, message?}` | 同意方需要知道是否真的建立（申请可能已被撤销） |
| 64 | C→S | `FRIEND_REJECT` | `{fromUserId}` | 不通知申请方（FR-F3），但双方状态都要落库 |
| 65 | S→C | `FRIEND_REJECT_RESULT` | `{ok, code?, message?}` | 拒绝一条已处理的申请时，界面要知道"没删成"，否则本地白删 |

`FRIEND_ADD_RESULT` / `FRIEND_ACCEPT_RESULT` / `FRIEND_REJECT_RESULT` 三者**同构**（同一个 `FriendOpResult`），
`ok=false` 时 `code` 必填，取值见 §5。三帧共用一个结构体是为了让客户端三处处理逻辑一致，
但类型名不复用 `REGISTER_RESULT` 的 —— 那不是注册结果。

### 3.2 控制扩展段（type 50–59，P2P 身份反查）

P2P 被动方在握手后拿得到对端证书指纹，却不知道这个指纹属于谁（问题陈述见 §7.2）。
这一对帧让被动方向服务端询问归属，**服务端目录是归属的唯一真源**。

| type | 方向 | 名称 | payload | 为什么需要 |
|---|---|---|---|---|
| 50 | C→S | `PEER_IDENTIFY_REQ` | `{certFingerprint}` | 被动方手里只有指纹，没有身份 |
| 51 | S→C | `PEER_IDENTIFY` | `{userId?}` | 反查结果；查不到时 `userId` 缺省 |

约定：

- **只对好友作答**：指纹对应的用户不是请求者的好友时，一律返回 `userId` 缺省。
  否则这个接口就成了「指纹 → 用户」的映射器：指纹本身不可枚举，但它会把这个人的身份
  泄露给关系之外的人。
- `userId` 缺省 = 无法确认，被动方**按拒绝处理**，不区分"不是好友"与"没上报端点"。
- 每连接只在握手时查一次；每会话限流（建议 30 次/分钟），防止拿它当探测器刷。
- 反查是**控制通道**上的请求-应答，与 §3 的其它业务帧一样受 token 鉴权保护（未认证回 `1003`）。

`FRIEND_PENDING.items[].ts` 是 `createdAt` 的 Unix 秒。

## 4. P2P 通道（客户端 ↔ 客户端，type 20–49）

| type | 名称 | payload |
|---|---|---|
| 20 | `HELLO` | `{userId, nickname, avatar, ts, sign}` |
| 21 | `TEXT` | `{msgId, ts, content, burn?, revealSec?}` |
| 22 | `ACK` | `{msgId, ts}` |
| 23 | `TYPING` | `{isTyping}` |
| 24 | `READ` | `{msgId}` |
| 30 | `FILE_OFFER` | `{fileId, name, size, sha256, chunkSize, burn?, aesKey?, iv?}` |
| 31 | `FILE_ACCEPT` | `{fileId}` |
| 32 | `FILE_REJECT` | `{fileId, reason}` |
| 33 | `FILE_CHUNK` | 二进制：`fileId:u32 \| seq:u32 \| data` |
| 34 | `FILE_DONE` | `{fileId, sha256}` |
| 35 | `FILE_ERROR` | `{fileId, reason}` |
| 39 | `BYE` | `{reason}` |

`HELLO` 的 `userId` 是**断言，不是凭据**：`sign` 是个性签名（个人简介文本），不是密码学签名。
被动方必须先按 §7.2 完成指纹反查，再拿结果与 `HELLO.userId` 比对，不一致回
`BYE{reason:"identity_mismatch"}`。把 `HELLO` 当成身份证明，等于允许任何人自称是别人。

### 4.1 `FILE_CHUNK` 不使用 JSON

文件块若 base64 进 JSON，体积膨胀 33% 且解析开销大。因此该类型的 payload 直接是二进制：

```
 0        4        8                       8+n
 +--------+--------+-----------------------+
 | fileId:u32 | seq:u32 |      data          |
 +--------+--------+-----------------------+
```

块大小 `64 KiB`（末块可短）。接收方按 `seq` 顺序落盘到 `.part` 文件，`FILE_DONE` 时校验整体 `sha256`，
一致则改名转正，不一致则删除并回 `FILE_ERROR`。

### 4.2 幂等与去重

- `msgId` 为 UUID v4，**发送方生成**。接收方按 `(ownerId, msgId)` 唯一索引去重：
  同一 `msgId` 收到两次视为重传，直接回 `ACK`、不重复落库。
- 短期断线重连后，未收到 `ACK` 的消息按 `msgId` 重发一次。
- **已焚毁的消息**：同一 `msgId` 重传到达时只回 `ACK`，不落库、不重新渲染 —— 否则"烧掉的消息会复活"。

## 5. 错误码

| code | 含义 | 出现场景 |
|---|---|---|
| `1001` | 用户名或密码错误 | `LOGIN_ERR` |
| `1002` | 用户名已存在 | `REGISTER_RESULT` |
| `1003` | token 无效或过期 | 任意 C→S 帧 |
| `1004` | 用户不存在 | `FRIEND_ADD`（`PEER_QUERY` 不占这个码，见下） |
| `1005` | 已经是好友 / 已有待处理申请 | `FRIEND_ADD` |
| `1006` | 对方不在线，无法直连 | `PEER_ENDPOINT` 返回 `online=false` 后由客户端**本地**映射为提示文案，不占用线上字段 |
| `1007` | 输入格式非法 | `REGISTER_RESULT`（username / nickname / passwordHash 任一不符合格式约束）；`FRIEND_ADD_RESULT`（加自己为好友、验证消息超 100 字符） |
| `2001` | 文件校验失败 | `FILE_ERROR` |
| `2002` | 磁盘空间不足 | `FILE_ERROR` |

> `PEER_ENDPOINT(17)` **没有错误码字段**，"查无此人"与"对方没上报端点"一律用 `online=false` 表达。
> 客户端对这两种情况的处置本来就相同（提示"对方不在线，无法直连"），所以不为此扩字段：
> 加一个只为区分两者服务、而界面并不区分的字段，是给协议增加永久负担。

## 6. 版本演进约定

- 新增**可选**字段：直接加，`serde` 默认值兜底，`ver` 不变。
- 新增消息类型：分配未占用的 `type`，旧端按"未知类型丢弃"处理。
- **编号分段**（新增消息时先看这里）：`1–19` 基础控制段（已满）、`20–49` P2P、
  `50–59` 控制通道反查（`50` `PEER_IDENTIFY_REQ` / `51` `PEER_IDENTIFY`，见 §3.2）、
  `60–69` 好友域扩展（`60–65` 已占用）、`70+` 未分配。
  新消息只能落在本段边界内，不得跨段插空号复用。
- 破坏性变更（字段语义变化、删除字段）：`ver` 递增，握手时校验，不匹配直接断开并提示升级。

## 7. 传输层与 TLS

控制通道（§3）与 P2P 通道（§4）都运行在 TLS 之上。§2 的帧结构不变，只是这些字节来自加密连接。

通用约定：

- `ENDPOINT(6)` 上报 P2P 监听端口时，一并将本机证书指纹（SHA-256，十六进制小写）报给服务端。
- `PEER_ENDPOINT(17)` 返回对端端点时一并返回对端指纹（发起方的用法见 §7.1）。
- 客户端首次连接服务端时记录其指纹（TOFU），之后每次连接比对；不一致则断开并在界面提示"安全校验失败"。
- 握手失败**不允许**回退为明文 TCP；私钥永不传输、不落日志。
- 服务端只保存与转发公钥指纹，不接触任何私钥。
- **不做**证书链验证（自签，见 ADR-008），也**不做**自建 CA / 证书轮换 / 吊销。
  安全性不来自证书链，来自「指纹与服务端目录一致」这一次比对。

### 7.1 P2P 双向认证（mTLS）

P2P 两端都出示证书，但两个角色的用法不同：

| 角色 | 拿到什么 | 怎么用 |
|---|---|---|
| 发起方 | 服务端经 `PEER_ENDPOINT(17)` 下发的对端指纹 | 握手后比对，不一致立即回 `BYE{reason:"tls_fingerprint_mismatch"}` |
| 被动方 | 对端在握手中出示的客户端证书 | 取 DER 的 SHA-256（小写 hex）作对端指纹，走 §7.2 反查归属 |

被动方的证书校验回调**接受任意自签证书**。这是登记在案的决定，不是疏漏：

> 身份不是由证书内容证明的，而是由「该指纹 == 服务端目录中某个好友的指纹」证明的。
> 若改成"只信任一份本地维护的证书清单"，就得在每台机器上与好友列表同步这份清单 ——
> 于是多出一套会和好友关系漂移的信任状态。

**为什么必须 mTLS**：没有客户端证书，被动方连"对端确实持有某把私钥"这个事实都拿不到。
`HELLO.userId` 是自称，`sign` 是个性签名而非密码学签名（§4），两者都不构成身份证明。
"被动方持有对端指纹"这件事**只能**从握手里来，不能从对端报给你的字段里来。

### 7.2 被动方身份反查

被动方（TLS 服务端角色）在握手后按下列顺序确认对端身份：

1. 握手完成 → 取对端证书 DER 的 SHA-256，转小写 hex（与 `ENDPOINT` 上报格式逐字节一致）。
2. 读对端的第一帧，只允许 `HELLO(20)`，先缓存其 `userId` 断言（**此步不做任何放行**）。
3. 经控制通道发 `PEER_IDENTIFY_REQ(50){certFingerprint}`，等 `PEER_IDENTIFY(51){userId?}`。
4. `userId` 缺省 → 回 `BYE{reason:"identity_unknown"}` 并断开。
5. `userId` ≠ `HELLO.userId` → 回 `BYE{reason:"identity_mismatch"}` 并断开。
6. 一致 → 记录对端身份，此后正常解析 `TEXT` / `FILE_*` 等业务帧。

服务端实现约束：端点目录是 `userId → Endpoint`（内存字典），反查需要反向索引
`fingerprint → userId`。两者必须**同时**写入与移除，否则会出现"在线但查不到"。

**时序前提**：客户端登录后应**先**发 `ENDPOINT(6)` 再参与 P2P。未上报端点的用户在目录里
没有指纹，别人反查必然失败 —— 表现为"连不上"，而不是"连上了但不安全"。这条要写进客户端
启动顺序，否则调试时会误判成网络问题。

### 7.3 失败路径与连接生命周期

- 反查超时（>2s）→ 断开，**fail-closed**。不允许"先收消息、校验后补"：那样存在注入窗口。
- 校验完成前，除 `HELLO` 外的任何帧一律丢弃并断开（不缓冲、不排队）。
- `BYE.reason` 取值固定为：`identity_unknown` / `identity_mismatch` / `identity_timeout` /
  `tls_fingerprint_mismatch` / `bye`（正常关闭）。
- **控制通道断开时**：已建立的 P2P 连接**保持不动**（一次网络抖动不该打断正在传的文件），
  但**新建**连接一律拒绝，直到控制通道恢复。这条是"可用性让位于可验证性"的唯一折中，
  且只在建连瞬间生效。
- 反查失败只记日志（指纹前 8 位 + 对端 IP），不记完整指纹、不记 `HELLO` 内容。

## 8. 阅后即焚

`TEXT(21)` 与 `FILE_OFFER(30)` 增加可选字段，**不新增消息类型**（避免枚举表重排）。

| 字段 | 适用 | 说明 |
|---|---|---|
| `burn` | TEXT / FILE_OFFER | 默认 `false`；`true` 表示闪照 |
| `revealSec` | TEXT | 揭开时长（秒），发送方计算后下发，接收方直接用，避免两端公式不一致 |
| `aesKey` | FILE_OFFER | 32 字节密钥，Base64；与消息同帧传输（链路已 TLS） |
| `iv` | FILE_OFFER | 8 字节随机前缀，Base64，用作分块 nonce 基底 |

### 8.1 图片加密约定

- 算法 `AES-256-GCM`；每块独立 nonce，**12 字节 = 8 字节 `iv` 前缀 + 4 字节块序号（大端）**。
  块序号即 `FILE_CHUNK` 的 `seq`，天然唯一，杜绝 nonce 重用。
- 每块密文末尾附 16 字节 GCM tag；接收方解密失败立即回 `FILE_ERROR{reason:"decrypt_failed"}` 并清理。
- 密文按 `<sha256前缀>.burn` 落盘；`FILE_DONE` 校验整体 `sha256` 后保持密文形态，**不落地明文**。
- 查看时按块解密到内存并渲染，渲染完成即释放；不写临时文件、不进日志。

### 8.2 文字闪照

- `content` 在传输中仍是明文（链路已 TLS），接收方**落库时加密存储**，或在遮罩期间只把密文送入渲染层。
  两种实现都必须满足一条：**页面 DOM 中不出现明文字符**。
- `revealSec` 由发送方按 `clamp(3 + ceil(字数/8), 3, 15)` 计算，接收方只读不重算。

### 8.3 焚毁状态机

```
接收方：RECEIVED（密文/密文态，模糊） ──查看──→ REVEALING（倒计时） ──结束/松手──→ BURNED
                         └──────── 24h 未查看 ────────────────────────────────→ BURNED
发送方：SENT ──（发出即焚）──→ BURNED（只留占位）
```

`BURNED` 之后：DB 仅留 `burned=true` 与 `burnedAt`；磁盘密文删除；再次收到同 `msgId` 只回 `ACK`（§4.2）。

### 8.4 失败路径

| 情况 | 处理 |
|---|---|
| 解密失败 / 密文损坏 | 回 `FILE_ERROR`，气泡显示"闪照已损坏"，不重试 |
| 焚毁时文件被占用 | 重试 3 次，仍失败则界面提示"闪照未能彻底删除"，并在下次启动时重试 |
| 接收方离线 | **闪照不允许发送**（FR-B11）：发送方发出即焚，原文不复存在，补发无从谈起 → 直接提示"闪照需要对方在线"，**不入待发队列** |

## 9. 跨语言一致性与契约样本

客户端是 Rust、服务端是 C#（见 ADR-011），协议因此有**两份实现**。两份实现靠人工保持同步必然漂移，
所以用一批**契约样本**把它们锁在一起。

### 9.1 目录与格式

```
docs/protocol/fixtures/
├─ README.md                   # 格式说明与新增样本的步骤
├─ control/login.json          # {"type":1,"body":{...}}
├─ control/login_ok.json
└─ p2p/text_burn.json
```

每个样本是一个小 JSON，只有两个字段：

| 字段 | 含义 |
|---|---|
| `type` | 帧头里的 type 编号 |
| `body` | 期望的负载对象（**已展开的可读形式**，不是字符串） |

`FILE_CHUNK(33)` 不在样本范围内 —— 它的负载是二进制（`fileId:u32 | seq:u32 | data`），
由两侧各自的二进制解码单测覆盖。

### 9.2 两侧各跑什么断言

| 语言 | 断言 |
|---|---|
| Rust（`cargo test`） | 读样本 → `decode(type, body)` 成功 → `encode()` 结果与原 `body` 的 JSON 语义相等 |
| C#（`dotnet test`） | 读样本 → 反序列化成对应 record → 再序列化 → 与原 `body` 语义相等 |

"语义相等"= 解析成对象后逐字段比较，不比较字符串字面量（键顺序与空白不应导致失败）。

### 9.3 纪律

- **新增/修改消息时，先改本文，再加样本，最后改两侧代码**。样本是两份实现的共同验收标准。
- 样本缺失不算通过：每种受支持的消息都应至少有一个样本，测试里对"样本数"做断言。
- 样本里不要放真实口令、真实 IP、真实用户数据 —— 这些文件是公开的。

### 9.4 为什么值得多写这一层

协议漂移的典型症状是"字段名差一个下划线，对端收到空值"，本地各测各的都能过，一联调就懵。
契约样本把这种错误提前到单元测试，而且**用同一批文件约束两种语言**，比写两遍文档可靠。
这个机制本身也是讲代码时能说清的一个点：两端不是靠默契，是靠同一批样本。
