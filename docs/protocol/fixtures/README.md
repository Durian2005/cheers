# 契约样本（fixtures）

协议有两份实现 —— Rust（`shared/peerline-protocol`，客户端用）与 C#（`server/Protocol`，服务端用）。
本目录的文件是**两份实现的共同验收标准**：两侧测试读同一批 JSON，各自断言"能解出来、能原样编回去"。

规则来源见 [`../../protocol.md`](../../protocol.md) §9。

## 目录约定

```
fixtures/
├─ README.md               # 本文件
├─ control/                # 控制通道（type 1–19、50–59 身份反查、60–69 好友域、70–79 账号扩展）
│  └─ login.json
└─ p2p/                    # P2P 通道（type 20–39，不含二进制块帧）
   └─ text_burn.json
```

`control/` 目录同时收纳 `1–19`、`50–59`、`60–69` 与 `70–79` 四段：它们都是**同一条 TLS 控制连接上的帧**，
只是编号分段（见 `protocol.md` §3.2、§3.3 与 §6）。分派逻辑两侧都按"段落"判断，不能按 `ty <= 19` 硬分——
50/51 与 60–66、70–75 是本目录的样本，若误判为 P2P 会直接解码失败。

两侧的段落表都写死在测试里（Rust `is_control`、C# `CheckFixtures` 的区间参数），
新增分段要同时改这两处，以及 `ALL_TYPES` / `expectedCount` 的数量断言。

## 文件格式

只有两个字段：

```json
{
  "type": 1,
  "body": {
    "username": "alice",
    "passwordHash": "pbkdf2$demo$c2FsdA==$aGFzaA=="
  }
}
```

| 字段 | 说明 |
|---|---|
| `type` | 帧头里的 type 编号（见 protocol.md §3 / §4） |
| `body` | 负载对象，**展开写**，不要写成转义过的字符串 |

"语义相等"的判定：解析成对象后逐字段比较。键顺序、空白、缩进都不影响结果。

## 命名

`<模块>_<场景>.json`，小写加下划线。带可选字段的变体用后缀区分，例如：

- `text.json` —— 普通文本
- `text_burn.json` —— 闪照文本（带 `burn` / `revealSec`）
- `text_legacy.json` —— 缺可选字段的老版本报文（用于验证向前兼容）

## 新增样本的步骤

1. 先改 `docs/protocol.md`；
2. 在本目录加样本；
3. 改 `shared/peerline-protocol` 与 `server/Protocol`；
4. 两侧测试都要读这批文件，并断言样本数量。

## 禁止

- 不放真实口令、真实 IP、真实用户数据、真实文件路径 —— 本目录会随仓库公开。
- 不放二进制块帧（`FILE_CHUNK`）—— 它由两侧各自的二进制解码单测覆盖。
