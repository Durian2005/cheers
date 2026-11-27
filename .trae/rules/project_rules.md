# PeerLine 项目规则

> 这是 Trae 的项目规则入口。**开工前先完整读 `AGENTS.md`**，再看本文件。

## 必须遵守的硬约束

1. 交付物是**原生 Windows 程序**（Tauri），不是网页。禁止把功能做成 `localhost` 页面演示，禁止引入 Electron。
2. **聊天消息不经服务端转发**。服务端只做鉴权、好友关系、在线状态、端点查询。禁止把消息正文写入服务端数据库或日志。
3. 帧编解码**手写**（Rust 侧 `shared/peerline-protocol`、C# 侧 `server/Protocol`），
   不用 WebSocket / gRPC / 现成 IM SDK。
4. 数据库 Access 只走 MongoDB 8.x，双库：`im_server`（账号/好友/在线）、`im_client`（消息/会话/设置）。
5. 一好友一条独立 TCP 连接，不做多连接复用。

## 改动顺序（单向依赖，不许反向）

```
docs/protocol.md  →  docs/protocol/fixtures/  →  shared/peerline-protocol (Rust)  →  server/Protocol (C#)  →  两侧使用点
docs/data-model.md →  server/Db 或 client/src-tauri/src/store.rs
```

协议有两份实现（Rust 客户端 / C# 服务端），靠 fixtures 契约样本对齐，不许只改一侧。

## 代码边界

- 协议真源是 `docs/protocol.md`；Rust 侧实现在 `shared/peerline-protocol`，C# 侧在 `server/Protocol`。
  两处必须与文档逐条一致，由 `docs/protocol/fixtures/` 的契约样本校验，**不许只改一侧**。
- Vue 只经 `client/src/api/tauri.ts` 调 Rust；组件内禁止散落 `invoke`。
- Rust 只经 `events.rs` 向 Vue 推事件，事件名 `域:动作`（`msg:new`、`friend:presence`）。

## 注释

- 中文，写"为什么"不写"是什么"。
- Rust：`pub` 项必须有 `///`；C#：public 类型与方法必须有 `///` XML 注释。
  帧粘包处理、P2P 握手竞态、文件分块校验三处必须有块注释讲清算法。
- 不留注释掉的死代码；`TODO` 交付前清零。

## 提交

- 每个能编译/能跑的状态提交一次，格式 `feat|fix|docs|chore(模块): 说明`。
- **不要执行 `git push`**，推送由项目负责人决定。

## 工作方式

- 每次只做一个任务卡（`docs/tasks/M0.md` 里的 T0.x），做完自测通过再下一个。
- 动手前先说明：改哪些文件、怎么验证。不确定的产品决策给 2 个方案 + 推荐，等人拍板。
- 完成后报告：改了哪些文件、验证命令与输出、遗留问题。

## 环境

- `cargo` 在 `C:\Users\<user>\.cargo\bin`（Git Bash 里 PATH 用 `/c/Users/<user>/.cargo/bin`）
- MongoDB 8.2 已作为 Windows 服务运行，`127.0.0.1:27017`
- 服务端默认监听 `0.0.0.0:9000`
