# 应用层协议（wire format）

> 本文是**唯一的协议真源**。改协议：先改本文 → 再改 `shared/peerline-protocol` → 最后改两侧使用点。
> 版本：`v1`。实现见 `shared/peerline-protocol/src/frame.rs`（M0 落地）。

## 1. 为什么手写帧而不是 WebSocket / gRPC

TCP 是字节流，没有消息边界。本项目要处理的核心问题就是**定界**：粘包、半包、超长包。
这正是网络编程的基本功，所以帧编解码由项目自己实现（约 100 行），不引入 RPC 框架。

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

### 2.2 写帧约定

一次 `write_all` 写完整帧（头 + 负载拼在同一个缓冲区），避免头与体分两次发导致小包。
高并发写必须串行化（每连接一个写 task + `mpsc`）。

### 2.3 边界与错误

| 情况 | 处理 |
|---|---|
| `body_len` 超限 | 记日志 → 关闭连接。不尝试丢弃继续读（流已不可信） |
| JSON 解析失败 | 回 `ERROR` 帧（若可识别 `seq`）→ 丢弃该帧，连接保留 |
| 未知 `type` | 丢弃并记 `warn`，不 panic（向前兼容） |
| 读超时（90s 无任何帧） | 发 `PING`，两次无 `PONG` 判掉线 |

## 3. 控制通道（客户端 ↔ 服务端，type 1–19）

| type | 方向 | 名称 | payload |
|---|---|---|---|
| 1 | C→S | `LOGIN` | `{username, passwordHash}` |
| 2 | S→C | `LOGIN_OK` | `{userId, token, nickname, avatar}` |
| 3 | S→C | `LOGIN_ERR` | `{code, message}` |
| 4 | C→S | `REGISTER` | `{username, passwordHash, nickname}` |
| 5 | S→C | `REGISTER_RESULT` | `{ok, code, message}` |
| 6 | C→S | `ENDPOINT` | `{listenPort, lanIp}` |
| 7 | C→S | `FRIEND_LIST` | `{}` |
| 8 | S→C | `FRIEND_LIST` | `{items:[{userId,nickname,avatar,signature,online}]}` |
| 9 | C→S | `FRIEND_SEARCH` | `{keyword}` |
| 10 | S→C | `FRIEND_SEARCH_RESULT` | `{items:[{userId,nickname,avatar,relation}]}` |
| 11 | C→S | `FRIEND_ADD` | `{toUserId, message}` |
| 12 | S→C | `FRIEND_REQ` | `{fromUserId, nickname, message}` |
| 13 | C→S | `FRIEND_ACCEPT` | `{fromUserId}` |
| 14 | S→C | `FRIEND_ADDED` | `{friend:{userId,nickname,avatar}}` |
| 15 | S→C | `PRESENCE` | `{userId, online}` |
| 16 | C→S | `PEER_QUERY` | `{userId}` |
| 17 | S→C | `PEER_ENDPOINT` | `{userId, ip, port, online}` |
| 18 | C→S | `PING` | `{}` |
| 19 | S→C | `PONG` | `{}` |

`relation` 取值：`none` / `friend` / `pending_out` / `pending_in`。

## 4. P2P 通道（客户端 ↔ 客户端，type 20–49）

| type | 名称 | payload |
|---|---|---|
| 20 | `HELLO` | `{userId, nickname, avatar, ts, sign}` |
| 21 | `TEXT` | `{msgId, ts, content}` |
| 22 | `ACK` | `{msgId, ts}` |
| 23 | `TYPING` | `{isTyping}` |
| 24 | `READ` | `{msgId}` |
| 30 | `FILE_OFFER` | `{fileId, name, size, sha256, chunkSize}` |
| 31 | `FILE_ACCEPT` | `{fileId}` |
| 32 | `FILE_REJECT` | `{fileId, reason}` |
| 33 | `FILE_CHUNK` | 二进制：`fileId:u32 \| seq:u32 \| data` |
| 34 | `FILE_DONE` | `{fileId, sha256}` |
| 35 | `FILE_ERROR` | `{fileId, reason}` |
| 39 | `BYE` | `{reason}` |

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

## 5. 错误码

| code | 含义 | 出现场景 |
|---|---|---|
| `1001` | 用户名或密码错误 | `LOGIN_ERR` |
| `1002` | 用户名已存在 | `REGISTER_RESULT` |
| `1003` | token 无效或过期 | 任意 C→S 帧 |
| `1004` | 用户不存在 | `FRIEND_ADD` / `PEER_QUERY` |
| `1005` | 已经是好友 / 已有待处理申请 | `FRIEND_ADD` |
| `1006` | 对方不在线，无法直连 | `PEER_ENDPOINT` 后客户端提示 |
| `2001` | 文件校验失败 | `FILE_ERROR` |
| `2002` | 磁盘空间不足 | `FILE_ERROR` |

## 6. 版本演进约定

- 新增**可选**字段：直接加，`serde` 默认值兜底，`ver` 不变。
- 新增消息类型：分配未占用的 `type`，旧端按"未知类型丢弃"处理。
- 破坏性变更（字段语义变化、删除字段）：`ver` 递增，握手时校验，不匹配直接断开并提示升级。
