# PeerLine

**桌面端点对点即时通信。消息在客户端之间直连传输，服务端只做信令。**

![ci](https://github.com/Durian2005/peerline/actions/workflows/ci.yml/badge.svg)
![status](https://img.shields.io/badge/status-M3%20complete-brightgreen)
![platform](https://img.shields.io/badge/platform-Windows%2010%2B-lightgrey)
![stack](https://img.shields.io/badge/Rust-Tauri%20v2-orange)
![frontend](https://img.shields.io/badge/Vue-3%20%2B%20Vite-42b883)
![server](https://img.shields.io/badge/server-C%23%20%2F%20.NET%209-512bd4)
![db](https://img.shields.io/badge/MongoDB-8.x-4ea94b)
![license](https://img.shields.io/badge/license-MIT-green)

> 当前状态：**M0 骨架、M1 账号、M2 好友、M3 消息均已闭环**。
>
> 已经能用的：注册 / 登录（口令客户端 PBKDF2 派生后传输、服务端二次哈希）、控制通道常驻与断线自动重连、
> 用户搜索（精确优先）、好友申请与同意/拒绝、好友列表、在线状态实时推送（上下线 ≤1s 生效）、
> 待处理红点；**单聊文本**：两端 P2P 直连、送达回执、会话列表与未读数、本地历史、
> 离线排队与上线自动补发。界面为 Tauri 原生窗口，三栏布局、深浅色 token 化。
>
> **「服务端不经手消息」这条设计目标现在真的成立了**：消息只在两端之间传输，
> 服务端只负责账号、好友关系与端点发现（含 P2P 身份反查）。可以用抓包或服务端日志验证——
> 服务端日志里没有消息正文。
>
> 还没开始的：文件传输与设置页（M4）、安装包与完整验收文档（M5）。
>
> CI 覆盖协议层、客户端、服务端与前端四条构建链，全部在 Windows 上跑（服务端依赖 Schannel、
> 客户端依赖 WebView2，换平台跑绿没有意义）。界面级验收脚本各起三个真实客户端进程：
> `node scripts/e2e-m2-friends.mjs`（好友域，23 条断言）、
> `node scripts/e2e-m3-chat.mjs`（消息域，37 条断言）。

---

## 它解决什么

常见的即时通信是「客户端 → 服务器 → 客户端」：服务器转发了每一句话，也就看见了每一句话。

PeerLine 把服务端降级为**信令节点**——它只回答两个问题：

1. 这个账号的密码对不对？
2. 这个好友在线吗？他的直连地址是什么？

回答完之后，两个客户端直接建立 TCP 连接，文本与文件都在这条连接上流动。
**服务端日志里不会出现任何聊天内容**，这是可以现场证明的。

```
客户端 A ──┐                        ┌── 客户端 B
           ├─ ① 信令：登录 / 好友 / 端点查询 ──┐
           │                              ▼
           │                        信令服务端
           │                              ▲
           └──────── ② P2P 直连 TCP ──────┘
                     （文本 / 文件，不经服务端）
```

## 能力范围

已完成（M0–M3）：

- [x] 账号注册与登录（PBKDF2 加盐，明文口令不出本机；服务端只存二次哈希）
- [x] 控制通道常驻、心跳判活、断线自动重连并重新登录
- [x] 会话 token（24h 有效期 / 容量上限 / 同用户二次登录顶掉旧 token）
- [x] 好友搜索（精确匹配优先，`%` `_` 转义）、发送申请（可附验证消息）
- [x] 待处理申请列表、同意 / 拒绝、导航栏红点
- [x] 好友列表与在线状态实时推送（上线 / 下线 / 异常掉线）
- [x] 全链路 TLS（控制通道，自签证书 + 指纹校验，拒绝降级明文）
- [x] **P2P 直连**：双向 mTLS + 控制通道身份反查（指纹归属对不上就断开），双端同时发起自动去重
- [x] **单聊文本**：送达回执（ACK）、发送状态四态（发送中 / 已送达 / 排队 / 未送达可重发）
- [x] **同时与多个好友聊天**（每对好友一条独立连接，内容互不串台）
- [x] **本地落库**：历史分页、会话列表、未读数、重启后仍在
- [x] **离线队列**：对方不在线时排队（上限 500），对方上线后按序自动补发

未开始（按里程碑排期）：

- [ ] 文件与图片传输（64 KiB 分块 + SHA-256）、设置页、界面精修（M4）
- [ ] 闪照（阅后即焚）、已读回执（M4）
- [ ] 安装包与验收文档（M5）
- [ ] 群聊、云同步 —— 不在当前范围（见[已知限制](#已知限制)）

## 技术栈

| 层 | 选型 |
|---|---|
| 桌面壳 | Tauri v2（Rust，产物为原生 `.exe`） |
| 前端 | Vue 3 + Vite + Pinia + TypeScript |
| 客户端网络 | Rust `tokio`，自实现长度前缀帧（不用 RPC 框架） |
| 服务端 | **C# / .NET 9**，`TcpListener` + `SslStream` |
| 传输加密 | 自签证书 + 指纹校验，全链路 TLS（两端都不得回退明文） |
| 数据库 | MongoDB 8.x（服务端存关系，客户端存会话） |
| 构建 | `cargo` / `dotnet` / `npm` / `tauri build`（NSIS 安装包） |

## 文档

| 文件 | 内容 |
|---|---|
| [docs/architecture.md](docs/architecture.md) | 角色划分、连接时序、并发模型、架构风险 |
| [docs/protocol.md](docs/protocol.md) | 帧格式、消息类型表、错误码、TLS、契约样本 |
| [docs/data-model.md](docs/data-model.md) | 集合与字段、索引、一致性约定 |
| [docs/prd.md](docs/prd.md) | 产品需求：决策记录、7 组功能需求、验收标准 |
| [docs/decisions.md](docs/decisions.md) | 11 条设计决策的背景 / 决定 / 代价 |
| [docs/tasks/M0.md](docs/tasks/M0.md) | M0 的 10 张任务卡（可执行、可验收） |
| [docs/tasks/M1.md](docs/tasks/M1.md) | M1 账号体系任务卡 + 完成记录 |
| [docs/tasks/M2.md](docs/tasks/M2.md) | M2 好友域任务卡 + 界面实测留档 |
| [AGENTS.md](AGENTS.md) | 开发约定、里程碑、验收清单（面向协作的 AI 代理） |

## 目录结构（规划）

```
peerline/
├─ shared/peerline-protocol/    # Rust crate：帧编解码与消息定义（客户端依赖）
├─ server/                      # 信令服务端（C# / .NET 9）
├─ client/                      # 桌面客户端（Vue + src-tauri）
├─ docs/                        # 设计与协议文档
│  └─ protocol/fixtures/        # 契约样本：Rust 与 C# 的协议测试读同一批 JSON
└─ scripts/                     # 建库脚本、本地多实例启动
```

## 快速开始

> 现在能跑的：注册 → 登录 → 搜人 → 加好友 → 对方同意 → 双方列表同步 → **互发消息**
> （对方离线时排队，上线自动送达）→ 关掉客户端再开，历史还在。文件传输与设置页还没做（M4）。
> 自动化测试：`cargo test -p peerline-protocol`、`cargo test -p peerline-client`、`dotnet test server.Tests`；
> 界面级验收：`node scripts/e2e-m2-friends.mjs`（好友域）与 `node scripts/e2e-m3-chat.mjs`（消息域，
> 需先 `cd client && npx tauri build --debug --no-bundle`）。
> 前置工具：除 MongoDB Server 外还要装 **mongosh**（官方 zip 解压即可，Server 安装包不含它）。

预期步骤（不会变）：

```bash
# 1. 确保本机 MongoDB 在运行，并初始化库、索引与演示账号（可重复执行）
mongosh --eval "db.adminCommand({ping:1})"
mongosh --file scripts/init-db.js

# 2. 起信令服务端（默认 0.0.0.0:9000）
dotnet run --project server

# 3. 起客户端
cd client && npm install && npm run tauri dev
```

## 已知限制

| 限制 | 原因 |
|---|---|
| 证书为自签，首次连接记录指纹（TOFU） | 不建 CA；首次连接被冒充的风险靠人工核对指纹兜底 |
| 只支持同一局域网 / 双方公网可达 | 未实现 NAT 穿透；TURN 中继会重新引入"服务器转发"，与设计目标冲突 |
| 换机器看不到聊天历史 | 消息只存在本地库，不做云同步 |
| 对方离线时消息只能在本地排队 | 服务端不代存代发，避免持有消息正文；对方上线后由发送方客户端补发 |
| 闪照防不住截图 / 录屏 | 它降低的是"随手另存"与"长期留存"，不是密码学保护；文档见 [PRD §11](docs/prd.md) |
| Windows only（当前） | 打包与验证链路只在 Windows 上跑通，其他平台未测 |

## 路线图

| 阶段 | 内容 | 状态 |
|---|---|---|
| M0 | 骨架、协议层（Rust + C#）、契约样本、两端 TLS、建库脚本、桌面空窗 | **完成** |
| M1 | 注册 / 登录 / 会话 token / 断线重连 | **完成** |
| M2 | 好友体系与在线状态 | **完成** |
| M3 | P2P 直连、文本收发、多会话并发、本地落库 | **完成** |
| M4 | 文件传输、设置页、界面精修 | 未开始 |
| M5 | 测试用例、打包、文档 | 未开始 |

## 许可

[MIT](LICENSE)
