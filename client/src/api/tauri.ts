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
   * - 本地校验：`invalid_username` / `invalid_password` / `invalid_nickname`；
   * - 网络与信任层：`network` / `timeout` / `tls_fingerprint_mismatch` / `trust_storage` / …；
   * - 服务端拒绝：协议错误码字符串（`"1002"` 等，见 protocol.md §5）。
   */
  code?: string
  message?: string
}

/**
 * 注册新账号。本地校验（用户名 3–20 位 `[a-zA-Z0-9_]`、密码 ≥8、昵称 ≤24）
 * 不通过时返回 `ok:false`，不会发起任何网络请求。
 * 密码明文只经此参数传给 Rust 做 PBKDF2，不落盘、不进日志。
 */
export async function authRegister(
  addr: string,
  username: string,
  password: string,
  nickname: string,
): Promise<AuthOutcome> {
  if (!inTauri()) {
    return { ok: false, code: 'not_in_tauri', message: '当前不在桌面外壳内运行，无法注册' }
  }

  return invoke<AuthOutcome>('auth_register', { addr, username, password, nickname })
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

/** 登录页预填用的用户名（FR-A5 记住用户名）。没有记录时为 null。 */
export async function authLastUsername(): Promise<string | null> {
  if (!inTauri()) return null
  return invoke<string | null>('auth_last_username')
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
