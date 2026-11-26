# 架构设计

> 状态：设计定稿（M0 前）。改架构先改本文，再改代码。

## 1. 角色划分

PeerLink 由三类进程组成，职责互不重叠：

```mermaid
flowchart LR
  subgraph A["客户端 A（桌面应用）"]
    AUI["Vue 渲染层"]
    ANET["Rust 网络层<br/>控制通道 + P2P 监听"]
    ADB[("本地库<br/>im_client")]
    AUI <--> ANET
    ANET --> ADB
  end

  subgraph S["信令服务端"]
    SNET["会话与路由<br/>账号 / 好友 / 在线目录"]
    SDB[("im_server")]
    SNET <--> SDB
  end

  subgraph B["客户端 B（桌面应用）"]
    BNET["Rust 网络层"]
    BUI["Vue 渲染层"]
    BDB[("本地库<br/>im_client")]
    BUI <--> BNET
    BNET --> BDB
  end

  ANET -- "① 控制通道（登录/好友/端点查询）" --> SNET
  BNET -- "① 控制通道" --> SNET
  ANET <== "② P2P 直连 TCP：文本 / 文件" ==> BNET
```

| 角色 | 负责 | 明确不负责 |
|---|---|---|
| 客户端 | 界面、本地会话历史、P2P 收发、文件分块 | 不保存他人数据；不承担鉴权决策 |
| 服务端 | 注册登录鉴权、好友关系、在线状态、**端点目录** | **不接触消息正文**，不转发、不落盘聊天内容 |
| 数据库 | 服务端：账号/好友/在线会话；客户端：消息/会话/设置 | — |

## 2. 消息为什么绕开服务端

服务端在整个系统里只回答两个问题：

1. 「这个账号的密码对不对？」→ 鉴权
2. 「这个好友在线吗？他的直连地址是什么？」→ 端点目录

回答完之后，A 直接 `connect` 到 B 上报的 `ip:port`，之后所有文本帧、文件块都在这条连接上流动。
**服务端进程的日志里不会出现任何聊天内容**——这一点可以直接演示，也是本项目的核心卖点。

## 3. 连接建立时序

```mermaid
sequenceDiagram
  participant A as 客户端 A
  participant S as 信令服务端
  participant B as 客户端 B

  Note over B: 登录并上报端点
  B->>S: LOGIN(username, pwdHash)
  S-->>B: LOGIN_OK(userId, token)
  B->>S: ENDPOINT(listenPort)
  S-->>A: PRESENCE(B, online)

  Note over A: 发起会话
  A->>S: PEER_QUERY(B)
  S-->>A: PEER_ENDPOINT(B, ip, port, online)
  A->>B: TCP connect + HELLO
  B-->>A: HELLO（回声确认）
  A->>B: TEXT(msgId, content)
  B-->>A: ACK(msgId)
  Note over A,B: 两侧分别写入本地 im_client.messages
```

## 4. 并发模型

- 服务端：`tokio` 每连接一个 task，共享 `Arc<AppState>`（在线目录用 `RwLock<HashMap<UserId, Endpoint>>`）。
- 客户端：控制通道一个 task；**每个好友一条独立 P2P 连接**，各自一个读 task + 一个写 task
  （写侧走 `mpsc`，避免多窗口并发写同一 socket 导致帧交错）。
- 前端：所有网络事件由 Rust `emit` 到 Vue，Vue 只维护视图状态。

## 5. 同时与多个好友聊天

不做"单连接多路复用"，而是**一好友一连接**：

- 语义简单：关掉某个会话的连接不影响其他人；
- 故障隔离：对方断线只影响该会话；
- 可直接演示：3 个客户端在线，A 与 B、C 各持一条连接，互不阻塞。

UI 上默认单窗口切换会话，另提供「在新窗口打开」把某个会话拆成独立窗口（多屏/并排演示）。

## 6. 直连的边界与取舍

**当前范围**：同一局域网、同一台机器多实例、或双方各自有公网可达地址。这覆盖了课堂演示与真实的家庭/宿舍内网场景。

**明确不做的**：NAT 穿透（UDP 打洞 / STUN / TURN 中继）。原因：
- 打洞需要额外的协调协议与失败回退，工作量与调试成本远超本项目周期；
- **TURN 中继会重新引入"服务器转发消息"**，与本项目定位直接冲突。

**降级策略**：`PEER_ENDPOINT` 返回不可达时，UI 明确提示「对方不在同一网络，直连失败」，
而不是静默超时。伪失败比伪成功安全。

## 7. 双数据库

| 库 | 位置 | 内容 | 理由 |
|---|---|---|---|
| `im_server` | 服务端 | 账号、好友关系、在线会话 | 需要跨客户端共享，且必须由服务端裁决 |
| `im_client` | 每个客户端本地 | 消息、会话摘要、设置、文件缓存索引 | 聊天记录属于用户私有，放服务端等于"服务器看到了全部内容"，与设计目标冲突 |

两库都用 MongoDB，但**不共享集合、不跨库 join**，边界靠 `userId` 字段在应用层建立。

## 8. 已知架构风险

| 风险 | 影响 | 缓解 |
|---|---|---|
| 双方同时 `connect` | 出现两条连接、消息重影 | 约定按 `userId` 字典序保留一条，另一条收到 `BYE` 后关闭 |
| 端点过期（客户端换网络） | 连到旧地址失败 | 重连后重新 `ENDPOINT`；失败时重查一次 `PEER_QUERY` |
| 服务端单点 | 登录不可用（但已有会话不受影响） | 接受；本地历史与 P2P 链路不依赖服务端存活 |
| 桌面壳数据目录随卸载被清 | 聊天记录丢失 | 运行期数据放 `%LOCALAPPDATA%\PeerLinkData\`，与安装目录分离 |
