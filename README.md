# PeerLine

**桌面端点对点即时通信。消息在客户端之间直连传输，服务端只做信令。**

![ci](https://github.com/Durian2005/peerline/actions/workflows/ci.yml/badge.svg)
![status](https://img.shields.io/badge/status-M0%20complete-brightgreen)
![platform](https://img.shields.io/badge/platform-Windows%2010%2B-lightgrey)
![stack](https://img.shields.io/badge/Rust-Tauri%20v2-orange)
![frontend](https://img.shields.io/badge/Vue-3%20%2B%20Vite-42b883)
![server](https://img.shields.io/badge/server-C%23%20%2F%20.NET%209-512bd4)
![db](https://img.shields.io/badge/MongoDB-8.x-4ea94b)
![license](https://img.shields.io/badge/license-MIT-green)

> 当前状态：**M0 完成，M1（账号体系）未开始**。架构、协议、数据模型已定稿；协议层两侧
> （Rust crate 与 C# 项目）已落地，并用同一批契约样本互相校验；两侧身份（自签证书、私钥、指纹）
> 已落地并做过跨语言比对；服务端控制通道已用 TLS 接入，PING/PONG 可往返；桌面客户端（Tauri v2 + Vue 3）
> 能连上服务端、按 TOFU 记录并校验指纹、测出往返毫秒；建库脚本幂等可重复执行。
> 账号、好友、P2P 聊天尚未开始。
> CI 覆盖协议层、客户端、服务端与前端四条构建链，全部在 Windows 上跑（服务端依赖 Schannel、
> 客户端依赖 WebView2，换平台跑绿没有意义）。
> 本 README 描述设计目标与验收标准，不含"已完成"的虚假声明。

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

- [x] 账号注册与登录（PBKDF2 加盐，明文口令不出本机）
- [x] 好友搜索、申请、同意、备注
- [x] 在线状态推送（上线/下线/心跳掉线）
- [x] 单聊：文本、表情、送达回执、正在输入
- [x] **同时与多个好友聊天**（每对好友一条独立连接）
- [x] 文件与图片传输（64 KiB 分块 + SHA-256 校验）
- [x] 全链路 TLS 加密（控制通道 + P2P，自签证书 + 指纹校验）
- [x] 阅后即焚（文字 / 图片，单条可选；双方同焚，图片仅密文落盘）
- [x] 本地消息历史、会话列表、未读数
- [x] 基本配置：头像、昵称、签名、深/浅色主题、字号、提示音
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

> 现在能跑的是：服务端（TLS 控制通道 + PING/PONG）与客户端（界面外壳 + 点状态栏探测连通性，
> 首次连接记录服务端指纹，之后严格比对）。数据库初始化脚本已就绪，账号相关的读写要等 M1。
> 自动化测试：`cargo test -p peerline-protocol`、`cargo test -p peerline-client`、`dotnet test server.Tests`。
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
| M0 | 骨架、协议层（Rust + C#）、契约样本、两端 TLS、建库脚本、桌面空窗 | 进行中 |
| M1 | 注册 / 登录 / 会话 token / 断线重连 | 未开始 |
| M2 | 好友体系与在线状态 | 未开始 |
| M3 | P2P 直连、文本收发、多会话并发、本地落库 | 未开始 |
| M4 | 文件传输、设置页、界面精修 | 未开始 |
| M5 | 测试用例、打包、文档 | 未开始 |

## 许可

[MIT](LICENSE)
