/**
 * Vue 与 Tauri 的唯一通道。
 *
 * 组件里不允许直接 import @tauri-apps/api：换壳、在浏览器里 `npm run dev` 预览、
 * 或以后把某项能力改成 Rust 命令时，只有这一个文件要改。
 * 浏览器环境下所有窗口能力静默短路 —— 否则脱离 Tauri 打开页面会一路抛异常。
 */

import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'

/** 是否运行在 Tauri 壳内。Tauri v2 会注入 `__TAURI_INTERNALS__`。 */
export function inTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
}

/**
 * 订阅 Rust 侧的 `域:动作` 事件（AGENTS §4：事件名统一走这里，组件里不散落 listen）。
 *
 * 载荷按 `unknown` 透传，由 store 侧窄化——各事件的载荷形状见
 * `client/src-tauri/src/events.rs` 头部的清单，两边字段以 Rust 结构体为准。
 * 浏览器环境下返回空的取消函数，调用方不必判空。
 */
export async function onPeerlineEvent(
  event: string,
  handler: (payload: unknown) => void,
): Promise<() => void> {
  if (!inTauri()) return () => {}
  const unlisten = await listen<unknown>(event, (e) => handler(e.payload))
  return unlisten
}

export const windowApi = {
  async minimize(): Promise<void> {
    if (!inTauri()) return
    await getCurrentWindow().minimize()
  },

  async toggleMaximize(): Promise<void> {
    if (!inTauri()) return
    await getCurrentWindow().toggleMaximize()
  },

  async close(): Promise<void> {
    if (!inTauri()) return
    await getCurrentWindow().close()
  },

  async isMaximized(): Promise<boolean> {
    if (!inTauri()) return false
    return getCurrentWindow().isMaximized()
  },

  /**
   * 订阅窗口尺寸变化，用于同步「最大化 / 还原」按钮的图标。
   * 返回取消订阅函数；不在 Tauri 里时返回空的取消函数，调用方不必判空。
   */
  async onResized(handler: () => void): Promise<() => void> {
    if (!inTauri()) return () => {}
    return getCurrentWindow().onResized(handler)
  },
}

/** 控制通道探测的结果。字段与 Rust 侧 `PingResult` 一一对应。 */
export interface PingResult {
  ok: boolean
  rtt_ms?: number
  fingerprint?: string
  first_seen?: boolean
  /** 稳定错误码，界面按它选文案，不解析 error 字符串。 */
  code?: string
  error?: string
}

/**
 * 连接服务端并测一次心跳往返。
 *
 * 首次连接会在 Rust 侧记录对端指纹；已记录时严格比对，不一致返回
 * `code: "tls_fingerprint_mismatch"`，不会降级成明文。
 */
export async function pingServer(addr: string): Promise<PingResult> {
  if (!inTauri()) {
    return {
      ok: false,
      code: 'not_in_tauri',
      error: '当前不在桌面外壳内运行，无法建立连接',
    }
  }

  return invoke<PingResult>('ping_server', { addr })
}

/** 注册 / 登录命令的统一返回。字段与 Rust 侧 `AuthOutcome` 一一对应。 */
export interface AuthOutcome {
  ok: boolean
  /**
   * 失败原因码（稳定，界面按它选文案）：
   * - 本地校验：`invalid_account` / `invalid_password` / `invalid_nickname`；
   * - 网络与信任层：`network` / `timeout` / `tls_fingerprint_mismatch` / `trust_storage` / …；
   * - 服务端拒绝：协议错误码字符串（`"1002"` 等，见 protocol.md §5）。
   */
  code?: string
  message?: string
  /**
   * **注册时服务端分配的账号编号**（`202600001`）。
   *
   * 这是用户唯一能用来登录的东西——注册页不再让他自选用户名。
   * 注册失败时也可能带回（号已分配、但注册被拒，会跳号），界面要据此说清。
   */
  username?: string
}

/**
 * 注册新账号。只需昵称与密码——**账号编号由服务端分配**（`ALLOC_ACCOUNT(72)`）。
 *
 * 返回的 `username` 是分配到的编号，界面必须醒目展示并可复制：用户忘了它就没法登录。
 * 本地校验（密码 ≥8、昵称 1–24）不通过时返回 `ok:false`，不会发起任何网络请求。
 * 密码明文只经此参数传给 Rust 做 PBKDF2，不落盘、不进日志。
 */
export async function authRegister(
  addr: string,
  password: string,
  nickname: string,
): Promise<AuthOutcome> {
  if (!inTauri()) {
    return { ok: false, code: 'not_in_tauri', message: '当前不在桌面外壳内运行，无法注册' }
  }

  return invoke<AuthOutcome>('auth_register', { addr, password, nickname })
}

/**
 * 登录。返回 `ok:true` 表示**会话已启动**（本地校验通过并已建立常驻连接），
 * 真正的登录结果由 `auth:login_result` 事件异步到达；
 * 返回 `ok:false` 是本地校验失败，内联提示即可。
 */
export async function authLogin(
  addr: string,
  username: string,
  password: string,
): Promise<AuthOutcome> {
  if (!inTauri()) {
    return { ok: false, code: 'not_in_tauri', message: '当前不在桌面外壳内运行，无法登录' }
  }

  return invoke<AuthOutcome>('auth_login', { addr, username, password })
}

/** 登出：断开常驻会话并停止重连循环。记住的用户名保留（FR-A5）。 */
export async function authLogout(): Promise<void> {
  if (!inTauri()) return
  await invoke('auth_logout')
}

/**
 * 界面重载后接回仍在运行的会话。
 *
 * 返回 `true` 表示 Rust 侧会话还活着、已按登录时的形状重放 `auth:login_result`
 * （各 store 会自行加载会话列表 / 好友 / 设置）；`false` 表示确实没登着。
 *
 * 调用方**必须在事件监听挂好之后**再调，否则重放的事件没人接。
 */
export async function authResume(): Promise<boolean> {
  if (!inTauri()) return false
  return invoke<boolean>('auth_resume')
}

/** 删除类命令的返回。字段与 Rust 侧 `DeleteReply` 一一对应。 */
export interface DeleteReply {
  ok: boolean
  code?: string
  message?: string
  /** 受影响的会话（对方 userId）；只有删单条会带回它。 */
  convId?: string
  /** 删除条数。 */
  deleted: number
}

/** 删除一条消息（仅本机副本，对方设备不受影响）。 */
export async function deleteMessage(msgId: string): Promise<DeleteReply> {
  if (!inTauri()) {
    return { ok: false, code: 'not_in_tauri', message: '当前不在桌面外壳内运行', deleted: 0 }
  }
  return invoke<DeleteReply>('delete_message', { msgId })
}

/** 删除整个会话（仅本机副本）：消息与本机会话摘要一起清掉。 */
export async function deleteConversation(friendId: string): Promise<DeleteReply> {
  if (!inTauri()) {
    return { ok: false, code: 'not_in_tauri', message: '当前不在桌面外壳内运行', deleted: 0 }
  }
  return invoke<DeleteReply>('delete_conversation', { friendId })
}

/** 清空本机全部聊天记录（好友、账号、设置与磁盘文件都不动）。 */
export async function clearAllMessages(): Promise<DeleteReply> {
  if (!inTauri()) {
    return { ok: false, code: 'not_in_tauri', message: '当前不在桌面外壳内运行', deleted: 0 }
  }
  return invoke<DeleteReply>('clear_all_messages')
}

/** 登录页预填用的用户名（FR-A5 记住用户名）。没有记录时为 null。 */
export async function authLastUsername(): Promise<string | null> {
  if (!inTauri()) return null
  return invoke<string | null>('auth_last_username')
}

/** 改密码命令的返回。字段与 Rust 侧 `ChangePasswordOutcome` 一一对应。 */
export interface ChangePasswordOutcome {
  ok: boolean
  /**
   * 失败原因码：本地校验（`invalid_password` / `same_password`）、
   * 服务端协议码（`1001` 旧密码错 / `1007` 格式非法 / `1003` 登录失效）。
   */
  code?: string
  message?: string
}

/**
 * 修改密码。成功后服务端会作废该账号的 token，Rust 侧已顺手收掉本地会话，
 * 因此调用方应把界面切回登录页（`auth` store 会把 phase 置 guest）。
 */
export async function authChangePassword(
  oldPassword: string,
  newPassword: string,
): Promise<ChangePasswordOutcome> {
  if (!inTauri()) {
    return { ok: false, code: 'not_in_tauri', message: '当前不在桌面外壳内运行，无法修改密码' }
  }
  return invoke<ChangePasswordOutcome>('auth_change_password', { oldPassword, newPassword })
}

// ---------------------------------------------------------------------------
// 好友域（T2.6）。返回结构与 Rust 侧 `*Reply` 一一对应（camelCase）。
// ---------------------------------------------------------------------------

/** 好友列表 / 好友关系事件里的一条。 */
export interface FriendItem {
  userId: string
  nickname: string
  avatar?: string
  signature?: string
  online: boolean
}

/** 搜索结果里与我的关系。 */
export type Relation = 'none' | 'friend' | 'pending_out' | 'pending_in'

export interface SearchItem {
  userId: string
  /** 对方账号编号（`202600001`）。老服务端不下发时为 undefined，界面只显示昵称。 */
  username?: string
  nickname: string
  avatar?: string
  relation: Relation
}

/** 待我处理的好友申请。`ts` 是申请时间的 Unix 秒。 */
export interface PendingItem {
  fromUserId: string
  nickname: string
  avatar?: string
  signature?: string
  message: string
  ts: number
}

/** 申请 / 同意 / 拒绝的统一返回。 */
export interface FriendOpReply {
  ok: boolean
  code?: number
  message?: string
}

interface ListReply<T> {
  ok: boolean
  code?: number
  message?: string
  items: T[]
}

/** 按用户名搜索（FR-F1）。精确匹配排最前，结果已排除自己。 */
export async function friendSearch(keyword: string): Promise<ListReply<SearchItem>> {
  if (!inTauri()) return { ok: false, message: '当前不在桌面外壳内运行', items: [] }
  return invoke<ListReply<SearchItem>>('friend_search', { keyword })
}

/** 发送好友申请（FR-F2）。 */
export async function friendAdd(toUserId: string, message: string): Promise<FriendOpReply> {
  if (!inTauri()) return { ok: false, message: '当前不在桌面外壳内运行' }
  return invoke<FriendOpReply>('friend_add', { toUserId, message })
}

/** 拉取待我处理的申请（FR-F5）。 */
export async function friendPendingList(): Promise<ListReply<PendingItem>> {
  if (!inTauri()) return { ok: false, message: '当前不在桌面外壳内运行', items: [] }
  return invoke<ListReply<PendingItem>>('friend_pending')
}

/** 同意申请（FR-F3）。 */
export async function friendAccept(fromUserId: string): Promise<FriendOpReply> {
  if (!inTauri()) return { ok: false, message: '当前不在桌面外壳内运行' }
  return invoke<FriendOpReply>('friend_accept', { fromUserId })
}

/** 拒绝申请（FR-F3）。不通知申请方。 */
export async function friendReject(fromUserId: string): Promise<FriendOpReply> {
  if (!inTauri()) return { ok: false, message: '当前不在桌面外壳内运行' }
  return invoke<FriendOpReply>('friend_reject', { fromUserId })
}

/** 拉取好友列表（FR-F4）。 */
export async function friendList(): Promise<ListReply<FriendItem>> {
  if (!inTauri()) return { ok: false, message: '当前不在桌面外壳内运行', items: [] }
  return invoke<ListReply<FriendItem>>('friend_list')
}

// ---------------------------------------------------------------------------
// 消息域（T3.8）。类型与 Rust 侧 `StoredMessage` / `ConversationSummary` /
// `*Reply` 一一对应（`#[serde(rename_all = "camelCase")]`，字段名不得手改）。
// ---------------------------------------------------------------------------

/**
 * 消息状态。
 *
 * `delivered` 的含义是「对端 `ACK` 确认收到」，**不是**「已读」；
 * `read` 才是对端打开会话后回 `READ(24)` 的已读回执。界面上把两者混成一句话，
 * 会让用户以为对方看过消息，而实际上可能只是程序收下了。
 */
export type MessageStatus =
  | 'queued'
  | 'sending'
  | 'delivered'
  | 'failed'
  | 'read'
  /** 闪照已焚毁：本地只剩占位，`content` 与 `enc` 都已清空。 */
  | 'burned'

/** 一条本地消息。 */
export interface StoredMessage {
  /** 幂等键（UUID v4）。发送时由本端生成，重发沿用同一个。 */
  msgId: string
  /** 会话标识：对方 userId。 */
  convId: string
  /** `out` 自己发的 / `in` 收到的。 */
  direction: 'out' | 'in'
  /** 文本内容；文件消息为空串。 */
  content: string
  /** 毫秒时间戳。 */
  ts: number
  status: MessageStatus
  /** `text` / `file` / `image`。旧历史缺省按 `text` 处理。 */
  msgType?: MessageKind
  /** 文件元数据；文本消息没有。 */
  fileMeta?: FileMeta
  /** 闪照元数据；普通消息没有（存在即 `burn=true`）。 */
  burnMeta?: BurnMeta
}

/**
 * 闪照加密材料（data-model §3.1 `enc`）。
 *
 * `key` 与密文在同一台机器上（ADR-010）：这不是防本机的加密，
 * 目的是"库里、磁盘上搜不到明文"。
 */
export interface EncBlob {
  /** 算法标识，目前恒为 `A256GCM`。 */
  alg: string
  /** 文字闪照的密文（Base64，含 GCM tag）；图片闪照没有。 */
  cipher?: string
  /** AES-256 密钥（Base64）。 */
  key: string
  /** nonce 随机前缀（Base64）。 */
  iv: string
  /** 明文字符数（遮罩按它铺块）。 */
  len: number
}

/** 一条闪照的本地状态。`burnedAt` 非空即已焚毁。 */
export interface BurnMeta {
  burnedAt?: number
  /** 揭开时长（秒），发送方算好下发。 */
  revealSec?: number
  /** 解密材料；焚毁后消失。 */
  enc?: EncBlob
}

/** 会话列表一行（服务端不参与，来自本地库）。 */
export interface ConversationSummary {
  peerId: string
  /** 最后一条消息时间（毫秒）；从未有过为 0。 */
  lastMsgAt: number
  lastPreview: string
  unread: number
}

/** 发送结果。三种 `status` 对应界面上三句不同的话。 */
export interface SendResult {
  ok: boolean
  /** `queued` / `not_delivered` / `too_long` / `queue_full` / `storage` / … */
  code?: string
  message?: string
  msgId?: string
  status?: MessageStatus
}

export interface HistoryReply {
  ok: boolean
  code?: string
  message?: string
  items: StoredMessage[]
}

export interface ConversationsReply {
  ok: boolean
  code?: string
  items: ConversationSummary[]
}

/** P2P 建连结果。`role` 说明这条连接是本端发起还是接下的。 */
export interface P2pReply {
  ok: boolean
  code?: string
  message?: string
  role?: 'initiator' | 'acceptor'
}

/**
 * 发送一条文本（FR-M2）。
 *
 * `msgId` 由**调用方**生成并传下去：本地气泡先用同一个 id 上屏，
 * 随后到达的 `msg:status` 事件才能与这条气泡对上。让后端自己生成 id
 * 的话，事件到达时前端手里没有那个 id，状态就永远停在 `sending`。
 *
 * 返回前会等对端 `ACK`（最长 10 秒），所以调用方不要依赖它做「立刻上屏」。
 */
export async function sendText(
  friendId: string,
  content: string,
  msgId: string,
  burn = false,
): Promise<SendResult> {
  if (!inTauri()) return { ok: false, code: 'not_in_tauri', message: '当前不在桌面外壳内运行' }
  return invoke<SendResult>('send_text', { friendId, content, msgId, burn })
}

/**
 * 告诉对端"我正在输入"（protocol §4.4）。
 *
 * 返回是否真的发出去了。**调用方不要为 `false` 弹提示**——对方离线时
 * 少一行小字，比弹一个"输入提示发送失败"合理得多。
 *
 * 节流不在这里：`stores/chat.ts` 按 1.5 s 一次发 `true`、停手 2 s 补 `false`。
 */
export async function sendTyping(friendId: string, isTyping: boolean): Promise<boolean> {
  if (!inTauri()) return false
  return invoke<boolean>('send_typing', { friendId, isTyping })
}

/**
 * 回一条已读回执（protocol §4.5）。
 *
 * 表示「到 `msgId` 这条为止已读」：对端会把该会话里不晚于它的本端消息升级为已读。
 * 只走当前 P2P 直连，不排队；返回 `false` 说明没发出去，调用方不必提示。
 */
export async function sendReadReceipt(friendId: string, msgId: string): Promise<boolean> {
  if (!inTauri()) return false
  return invoke<boolean>('send_read_receipt', { friendId, msgId })
}

/**
 * 拉历史消息（FR-M7）。`before` 是向上翻页游标（毫秒时间戳，严格小于）。
 * 返回按时间**升序**，界面从上往下画即可。
 */
export async function history(
  friendId: string,
  before?: number,
  limit?: number,
): Promise<HistoryReply> {
  if (!inTauri()) return { ok: false, message: '当前不在桌面外壳内运行', items: [] }
  return invoke<HistoryReply>('history', { friendId, before, limit })
}

/** 会话列表（按最后消息时间倒序，排序在 Rust 侧已做）。 */
export async function conversations(): Promise<ConversationsReply> {
  if (!inTauri()) return { ok: false, code: 'not_in_tauri', items: [] }
  return invoke<ConversationsReply>('conversations')
}

/** 进入会话时清未读。失败不阻断界面——红点没清掉比打不开会话好。 */
export async function markRead(friendId: string): Promise<void> {
  if (!inTauri()) return
  await invoke('mark_read', { friendId })
}

/** 当前待发条数（FR-M13）。界面用它显示「等待对方上线（N 条）」。 */
export async function queuedCount(): Promise<number> {
  if (!inTauri()) return 0
  return invoke<number>('queued_count')
}

/**
 * 确保到某位好友的 P2P 连接已建立（T3.4）。
 *
 * 幂等：已有连接时直接返回。失败码是分类的——`offline`（对方不在线）、
 * `tls_fingerprint_mismatch`（证书变了，安全事件）、`identity_mismatch`
 * 各说各的话，界面不能把它们统一成「发送失败」。
 */
export async function ensureP2pSession(friendId: string): Promise<P2pReply> {
  if (!inTauri()) return { ok: false, code: 'not_in_tauri', message: '当前不在桌面外壳内运行' }
  return invoke<P2pReply>('p2p_ensure_session', { friendId })
}

// ---------------------------------------------------------------------------
// 文件域（T4.2–T4.4）。类型与 Rust 侧 `FileSendReply` / `FileOpReply` /
// `ImagePreviewReply` / `MsgEvent::File*` 一一对应。
// ---------------------------------------------------------------------------

/** 文件传输阶段（data-model §3.1 `fileMeta.state`）。 */
export type FileState =
  | 'offered'
  | 'transferring'
  | 'done'
  | 'failed'
  | 'canceled'
  | 'rejected'

/** 文件消息的传输元数据。字段与 Rust 侧 `FileMeta` 逐字对应。 */
export interface FileMeta {
  name: string
  size: number
  sha256: string
  chunkSize: number
  fileId: number
  state: FileState
  reason?: string
  transferred: number
  localPath?: string
}

/** 消息类型。旧历史缺省按 `text` 处理。 */
export type MessageKind = 'text' | 'file' | 'image'

/** 发送文件的返回。`ok` 只表示"已受理"，进度靠 `file:progress` 事件。 */
export interface FileSendResult {
  ok: boolean
  /** `peer_offline` / `too_large` / `not_found` / `storage` / `connection_lost` / … */
  code?: string
  message?: string
  msgId?: string
  fileId?: number
  total?: number
  msgType?: MessageKind
}

/** 接收 / 拒绝 / 取消的统一返回。 */
export interface FileOpResult {
  ok: boolean
  message?: string
}

/** 图片内联预览的返回。`too_large` 时界面降级为文件卡片。 */
export interface ImagePreviewResult {
  ok: boolean
  code?: string
  /** `data:image/png;base64,…`，直接给 `<img :src>`。 */
  dataUrl?: string
  size?: number
}

/**
 * 发送一个文件（FR-FL1）。超过 200 MB 在 Rust 侧就被拒（FR-FL7）。
 * 受理后传输在后台进行，卡片状态由 `file:progress` / `file:state` 事件驱动。
 */
export async function sendFile(
  friendId: string,
  path: string,
  burn = false,
): Promise<FileSendResult> {
  if (!inTauri()) return { ok: false, code: 'not_in_tauri', message: '当前不在桌面外壳内运行' }
  return invoke<FileSendResult>('send_file', { friendId, path, burn })
}

/** 同意接收（FR-FL2）。 */
export async function acceptFile(friendId: string, fileId: number): Promise<FileOpResult> {
  if (!inTauri()) return { ok: false, message: '当前不在桌面外壳内运行' }
  return invoke<FileOpResult>('accept_file', { friendId, fileId })
}

/** 拒绝接收（FR-FL2）。发送方看到"对方已拒绝"。 */
export async function rejectFile(friendId: string, fileId: number): Promise<FileOpResult> {
  if (!inTauri()) return { ok: false, message: '当前不在桌面外壳内运行' }
  return invoke<FileOpResult>('reject_file', { friendId, fileId })
}

/** 取消传输（FR-FL4）。双方都可以点。 */
export async function cancelFile(friendId: string, fileId: number): Promise<FileOpResult> {
  if (!inTauri()) return { ok: false, message: '当前不在桌面外壳内运行' }
  return invoke<FileOpResult>('cancel_file', { friendId, fileId })
}

/**
 * 用系统方式打开路径。`reveal=true` 时在资源管理器里定位文件（打开所在文件夹），
 * `false` 时用默认程序打开（图片看大图用系统看图工具，不内置查看器）。
 */
export async function openPath(path: string, reveal: boolean): Promise<FileOpResult> {
  if (!inTauri()) return { ok: false, message: '当前不在桌面外壳内运行' }
  return invoke<FileOpResult>('open_path', { path, reveal })
}

/**
 * 读取图片做内联预览。经 Rust 转 base64 data URL，
 * 不用资产协议直指磁盘路径——那会把任意路径暴露成可请求的资源。
 * 超过 8 MB 返回 `too_large`，界面降级为文件卡片。
 */
export async function readImagePreview(path: string): Promise<ImagePreviewResult> {
  if (!inTauri()) return { ok: false, code: 'not_in_tauri' }
  return invoke<ImagePreviewResult>('read_image_preview', { path })
}

/**
 * 系统文件选择对话框（tauri-plugin-dialog）。
 * 单选：PRD FR-FL1 定的是"单次选择一个文件"。
 */
export async function pickFile(): Promise<string | null> {
  if (!inTauri()) return null
  const { open } = await import('@tauri-apps/plugin-dialog')
  const picked = await open({ multiple: false, directory: false })
  return typeof picked === 'string' ? picked : null
}

/** `file:progress` 事件载荷。节流到 100ms / 1%，只推进度条。 */
export interface FileProgressPayload {
  peerId: string
  msgId: string
  fileId: number
  transferred: number
  total: number
  bps: number
}

/** `file:state` 事件载荷。阶段切换（终态必发）。 */
export interface FileStatePayload {
  peerId: string
  msgId: string
  fileId: number
  state: FileState
  reason?: string
  /** 接收完成后的落盘路径；只有"本端收到的文件"才有，卡片靠它显示「打开文件夹」。 */
  localPath?: string
}

// ---------------------------------------------------------------------------
// 设置与资料（T4.5 / T4.6）。类型与 Rust 侧 `Settings` / `SettingsReply` /
// `ProfileUpdateReply` 一一对应。
// ---------------------------------------------------------------------------

export type ThemeName = 'dark' | 'light'
/** 聊天区背景：纯色 / 细网格 / 柔和渐变。 */
export type Wallpaper = 'plain' | 'grid' | 'tint'
/** 发送键。取值大小写敏感——Rust 侧按这两个字符串校验。 */
export type SendKey = 'Enter' | 'Ctrl+Enter'

/**
 * 本机设置。
 *
 * **没有可选字段**：缺省值只在 Rust 侧定义（决策 D10），拿到的一定是完整五项。
 * 前端不要写 `settings.theme ?? 'dark'` 这种兜底，那等于造了第二份默认值。
 */
export interface Settings {
  theme: ThemeName
  /** 12–20，基准 13 = 1.0 倍。 */
  fontSize: number
  wallpaper: Wallpaper
  soundOn: boolean
  sendKey: SendKey
}

/** 部分更新：只带要改的项。 */
export interface SettingsPatch {
  theme?: ThemeName
  fontSize?: number
  wallpaper?: Wallpaper
  soundOn?: boolean
  sendKey?: SendKey
}

/** 设置读写的统一返回。失败时 `settings` 是库里的现值，用于回滚界面。 */
export interface SettingsReply {
  ok: boolean
  /** `not_logged_in` / `storage_unavailable` / `storage_error` / `invalid_value` / `empty_patch`。 */
  code?: string
  /** `invalid_value` 时指出哪一项（`fontSize` 等）。 */
  field?: string
  message?: string
  settings: Settings
}

/** 落库后的完整资料（`PROFILE_UPDATED.user`）。 */
export interface ProfileUser {
  nickname: string
  avatar?: string
  signature?: string
}

/** 资料更新的返回。 */
export interface ProfileUpdateResult {
  ok: boolean
  /** 本地校验：`invalid_nickname` / `invalid_signature` / `invalid_avatar` / `empty_patch`；服务端拒绝：`"1007"` 等。 */
  code?: string
  message?: string
  user?: ProfileUser
}

/** 读本机设置。 */
export async function settingsGet(): Promise<SettingsReply> {
  // 浏览器预览（无 Tauri）时给一份与 Rust 缺省一致的值。这是**唯一**允许在前端
  // 出现默认值的地方：没有壳就没有库，此时连"谁登录了"都不存在。
  if (!inTauri()) {
    return {
      ok: false,
      code: 'not_in_tauri',
      settings: { theme: 'dark', fontSize: 13, wallpaper: 'plain', soundOn: true, sendKey: 'Enter' },
    }
  }
  return invoke<SettingsReply>('settings_get')
}

/**
 * 写设置。改动即写库，没有"保存"按钮。
 * 返回 `ok:false` 时 `settings` 是库里的当前值，调用方用它回滚界面。
 */
export async function settingsSet(patch: SettingsPatch): Promise<SettingsReply> {
  if (!inTauri()) {
    return {
      ok: false,
      code: 'not_in_tauri',
      settings: { theme: 'dark', fontSize: 13, wallpaper: 'plain', soundOn: true, sendKey: 'Enter' },
    }
  }
  return invoke<SettingsReply>('settings_set', { patch })
}

/**
 * 改个人资料（FR-S1）。三项都可选，`undefined` 表示不动。
 * 重名、超长等由服务端判定，界面只负责把 `message` 内联显示出来。
 */
export async function profileUpdate(patch: {
  nickname?: string
  signature?: string
  avatar?: string
}): Promise<ProfileUpdateResult> {
  if (!inTauri()) return { ok: false, code: 'not_in_tauri', message: '当前不在桌面外壳内运行' }
  return invoke<ProfileUpdateResult>('profile_update', patch)
}

/** 本机证书指纹（小写 hex）。关于页展示与复制用，前端不自己算。 */
export async function identityFingerprint(): Promise<string | null> {
  if (!inTauri()) return null
  return invoke<string | null>('identity_fingerprint')
}

/** 应用版本号（取 `tauri.conf.json` 的 version，不写死在前端）。 */
export async function appVersion(): Promise<string | null> {
  if (!inTauri()) return null
  const { getVersion } = await import('@tauri-apps/api/app')
  return getVersion()
}

// ---------------------------------------------------------------------------
// 闪照（T4.7–T4.9）。明文只经这些命令的返回值进入界面，不进事件流。
// ---------------------------------------------------------------------------

/** 揭开文字闪照的返回。`code` 为 `burned` 表示已销毁（不是错误）。 */
export interface RevealTextResult {
  ok: boolean
  /** `not_burn` / `burned` / `missing_key` / `decrypt_failed` / `storage` / `not_logged_in`。 */
  code?: string
  message?: string
  /** 明文。只在这一刻存在于前端内存。 */
  content?: string
  revealSec?: number
}

/** 焚毁结果。`cleanup_failed` = 库里已标记销毁，但磁盘密文没删掉。 */
export interface BurnResult {
  ok: boolean
  code?: string
  message?: string
}

/** 揭开一条文字闪照（FR-B3）。 */
export async function revealBurnText(msgId: string): Promise<RevealTextResult> {
  if (!inTauri()) return { ok: false, code: 'not_in_tauri', message: '当前不在桌面外壳内运行' }
  return invoke<RevealTextResult>('reveal_burn_text', { msgId })
}

/**
 * 揭开一张图片闪照（FR-B5）。返回 `data:image/...;base64,…`。
 * `burned` / `decrypt_failed` / `not_ready` 各自对应界面上不同的一句话。
 */
export async function revealBurnImage(msgId: string): Promise<ImagePreviewResult> {
  if (!inTauri()) return { ok: false, code: 'not_in_tauri' }
  return invoke<ImagePreviewResult>('reveal_burn_image', { msgId })
}

/** 焚毁一条闪照（FR-B4）。幂等：重复调用不会把焚毁时间往后推。 */
export async function burnMessage(msgId: string): Promise<BurnResult> {
  if (!inTauri()) return { ok: false, code: 'not_in_tauri' }
  return invoke<BurnResult>('burn_message', { msgId })
}

/** 启动时清理：24h 未查看的闪照 + 上次没删干净的密文。 */
export interface PurgeResult {
  ok: boolean
  code?: string
  purged: number
  cleaned: number
  failed: number
}

export async function purgeExpiredBurns(): Promise<PurgeResult> {
  if (!inTauri()) return { ok: false, code: 'not_in_tauri', purged: 0, cleaned: 0, failed: 0 }
  return invoke<PurgeResult>('purge_expired_burns')
}

/** `burn:burned` 事件载荷：后端完成焚毁后广播，多窗口同步。 */
export interface BurnedPayload {
  msgId: string
  /** 磁盘密文是否也删掉了（false 时界面要如实提示）。 */
  cleaned: boolean
}
