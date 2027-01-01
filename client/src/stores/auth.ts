/**
 * 账号状态机：guest（登录/注册页）⇄ authed（主界面）。
 *
 * 职责：
 * - 发起注册 / 登录 / 登出（命令封装见 api/tauri.ts）；
 * - 消费 `auth:*` 事件——登录结果是**异步**到达的（会话先建连再 LOGIN），
 *   所以 `loginPending` 期间界面显示"连接中"，事件来了才定去留；
 * - 持有当前账号身份（userId / nickname / avatar），主界面从这读。
 *
 * 密码明文只出现在命令参数里，本 store 不存、不进 localStorage。
 * 事件载荷形状以 `client/src-tauri/src/events.rs` 头部清单为准。
 */

import { ref } from 'vue'
import { defineStore } from 'pinia'
import {
  authChangePassword,
  authLastUsername,
  authLogin,
  authLogout,
  authRegister,
  authResume,
  onPeerlineEvent,
} from '../api/tauri'
import type { ChangePasswordOutcome } from '../api/tauri'
import { useChatStore } from './chat'

export type AuthPhase = 'guest' | 'authed'

/** 登录被拒的原因（本地校验或服务端 1001/1003 等）。 */
export interface AuthError {
  code: string
  message: string
}

/** 注册命令的返回（`AuthOutcome`）。 */
export interface RegisterOutcome {
  ok: boolean
  code?: string
  message?: string
  /** 服务端分配的账号编号；注册被拒时也可能有值（号已分配、会跳号）。 */
  username?: string
}

export const useAuthStore = defineStore('auth', () => {
  const phase = ref<AuthPhase>('guest')
  const userId = ref<string | null>(null)
  /**
   * 自己的账号编号（`202600001`）。**不等于 `userId`**——后者是服务端 ObjectId，
   * 只在内部当主键用。编号是用户唯一能对外报出的身份，设置页要显示它。
   * 老服务端不下发时为 null，界面显示"未同步"。
   */
  const accountNumber = ref<string | null>(null)
  const nickname = ref<string | null>(null)
  const avatar = ref<string | null>(null)
  /** 个性签名（`LOGIN_OK` 下发，T4.6）。设置页用它回显当前值。 */
  const signature = ref<string | null>(null)

  /** 登录页预填（FR-A5 记住用户名；密码永不记住）。 */
  const lastUsername = ref<string | null>(null)

  /** `auth_login` 返回 ok 后、`auth:login_result` 事件到达前的过渡。 */
  const loginPending = ref(false)
  /**
   * `auth_login` 命令在途（本地校验 + PBKDF2 派生 + 建连）。
   *
   * 与 `loginPending` 分开是因为两者时序不同、出口也不同：命令在途时**还不能取消**——
   * 会话还没建起来，此刻点"取消"只会把随后建好的会话变成没人认领的孤儿连接。
   * 所以按钮在途期间显示"登录中…"，命令返回后才变成可点的"取消登录"。
   */
  const loginSubmitting = ref(false)
  /** 登录被拒（含重连后凭据失效被踢回）。显示在登录表单内联区。 */
  const loginError = ref<AuthError | null>(null)
  /** 安全资信失败（指纹不符 / 信任存储损坏）——与普通登录错误分开呈现。 */
  const securityError = ref<string | null>(null)
  /** 注册成功后带回去的用户名 + 提示（注册成功 → 回登录页自动填入）。 */
  const registeredUsername = ref<string | null>(null)

  function backToGuest(): void {
    phase.value = 'guest'
    loginPending.value = false
    // 回登录页必须连会话缓存一起清：本地库按窗口档案（`im_client`）存、**不按账号隔离**，
    // 不清的话换账号登录会看到上一个账号的会话列表。实测后果是列表里出现一条对端
    // 等于自己的会话——点进去还能给自己发消息，标题回退显示一串 userId（好友列表里没有自己）。
    // 这是主体切换时没丢弃客体副本，不是数据层越权：所有本地查询本来就带 ownerId。
    useChatStore().clear()
  }

  function clearIdentity(): void {
    userId.value = null
    accountNumber.value = null
    nickname.value = null
    avatar.value = null
    signature.value = null
  }

  /**
   * 资料保存成功后更新本地身份（T4.6）。
   *
   * 用 `PROFILE_UPDATED.user` 直接覆盖，**不再拉一次** `FRIEND_LIST`：
   * 服务端回的是落库后的完整值，重新拉列表既慢又可能拿到推送前的旧快照。
   * 好友侧由服务端推 `FRIEND_PROFILE(66)` 更新。
   */
  function applyProfile(profile: {
    nickname: string
    avatar?: string | null
    signature?: string | null
  }): void {
    nickname.value = profile.nickname
    // `null` 是"清空了"，与"没传"（undefined）不同：服务端返回的是完整资料，
    // 用 `??` 兜底会把"用户主动清空头像"变成"保持原样"。
    avatar.value = profile.avatar ?? null
    signature.value = profile.signature ?? null
  }

  /**
   * 注册事件监听。App 启动时调用一次（标志位防热重载重复挂 listen）。
   */
  let wired = false
  async function init(): Promise<void> {
    if (wired) return
    wired = true

    lastUsername.value = await authLastUsername()

    await onPeerlineEvent('auth:login_result', (payload) => {
      const data = payload as {
        ok: boolean
        userId?: string
        username?: string
        nickname?: string
        avatar?: string
        signature?: string
        code?: number
        message?: string
      }

      loginPending.value = false

      if (data.ok) {
        phase.value = 'authed'
        loginError.value = null
        securityError.value = null
        userId.value = data.userId ?? null
        accountNumber.value = data.username ?? null
        nickname.value = data.nickname ?? null
        avatar.value = data.avatar ?? null
        signature.value = data.signature ?? null
        return
      }

      // 已登录状态下被拒 = 重连后的重新登录失败（例如密码在别处被改）：
      // 会话已终态停止，踢回登录页让用户重新输入。
      backToGuest()
      clearIdentity()
      loginError.value = {
        code: data.code != null ? String(data.code) : 'login_failed',
        message: data.message ?? '登录失败',
      }
    })

    await onPeerlineEvent('auth:tls_mismatch', () => {
      backToGuest()
      clearIdentity()
      securityError.value = '服务端指纹与记录不一致，连接已停止。若服务端确已换证书，请联系管理员处理'
    })

    await onPeerlineEvent('auth:trust_broken', (payload) => {
      backToGuest()
      clearIdentity()
      const message = (payload as { message?: string } | null)?.message
      securityError.value = message ? `信任记录损坏，无法连接：${message}` : '信任记录损坏，无法连接'
    })
  }

  /**
   * 界面重载后接回仍在运行的会话（右键「刷新」/ F5 / WebView2 崩溃恢复）。
   *
   * 这里只负责问一声：真正的状态迁移由 Rust 重放的 `auth:login_result` 完成，
   * 与真实登录走同一条路径。若在这里自己拉一遍会话列表与好友，就成了第二份
   * 加载逻辑——漏一项，缺陷只在"重载过"的窗口里出现，最难复现。
   *
   * 必须在 `init()` 之后调用：监听还没挂上时重放的事件会被丢掉。
   */
  async function resume(): Promise<boolean> {
    try {
      return await authResume()
    } catch {
      // 命令本身失败（旧版本没有这条命令、后端异常）不该让应用启动卡在异常里：
      // 退回登录页，用户重新登录即可，代价只是一次口令。
      return false
    }
  }

  /**
   * 登录。返回 false 表示本地就拦下了（校验失败/重复点击），界面直接内联提示；
   * 返回 true 表示会话已启动，去留由 `auth:login_result` 事件决定。
   *
   * `loginPending` 必须在**发命令之前**置位。服务端对「未注册 / 错密码」是立即拒绝，
   * `auth:login_result` 经常抢在命令返回之前就到达——事件处理器此时已把 pending 复位、
   * 并把 `loginError` 写好。若等命令返回再置 true，就会把刚复位的 pending 覆盖回 true，
   * 界面从此永久停在「取消登录（连接中…）」，再点只会走取消分支，用户再也登不进去。
   * （现象：先输错一次、再输正确密码，登录按钮毫无反应、状态栏显示未连接。）
   */
  async function login(addr: string, username: string, password: string): Promise<boolean> {
    if (loginSubmitting.value || loginPending.value) return false
    loginError.value = null
    securityError.value = null
    registeredUsername.value = null
    lastUsername.value = username

    loginSubmitting.value = true
    loginPending.value = true
    try {
      const outcome = await authLogin(addr, username, password)
      if (!outcome.ok) {
        // 本地校验就没过：会话没启动，不会有事件来复位 pending，得自己收。
        loginPending.value = false
        loginError.value = {
          code: outcome.code ?? 'invalid_input',
          message: outcome.message ?? '输入格式不正确',
        }
        return false
      }
      // 注意这里**不能**再置 pending：命令在途期间事件可能已经定论（成功或被拒）。
      return true
    } catch (err) {
      // 命令本身抛异常（命令不存在 / 参数序列化失败）时不能让 pending 永久卡住。
      // 只在事件还没定论时覆盖，否则会把已经到达的拒绝原因冲掉。
      if (loginPending.value) {
        loginPending.value = false
        loginError.value = {
          code: 'invoke_failed',
          message: err instanceof Error ? err.message : String(err),
        }
      }
      return false
    } finally {
      loginSubmitting.value = false
    }
  }

  /**
   * 注册。只需昵称与密码——账号编号由服务端分配。
   *
   * 成功时把编号记进 `registeredUsername` 并作为"上次登录名"预填：
   * 编号是他唯一的登录凭据，界面必须给他看一遍再进登录页。
   */
  async function register(
    addr: string,
    password: string,
    nicknameInput: string,
  ): Promise<RegisterOutcome> {
    const outcome = await authRegister(addr, password, nicknameInput)
    if (outcome.ok && outcome.username) {
      registeredUsername.value = outcome.username
      lastUsername.value = outcome.username
    }
    return outcome
  }

  /** 登出：断开常驻会话（协议上登出 = 断开，无 LOGOUT 帧），回登录页。 */
  async function logout(): Promise<void> {
    await authLogout()
    backToGuest()
    clearIdentity()
    loginError.value = null
    securityError.value = null
  }

  /**
   * 改密码。
   *
   * 成功后服务端已作废本账号的 token，Rust 侧同时收掉了会话与 P2P 身份，
   * 所以这里只需把状态机推回 guest——界面会自动回登录页（`lastUsername` 保留，编号仍在）。
   * **不要**在这里再调 `authLogout()`：连接已经断了，多发一次只会白等。
   */
  async function changePassword(
    oldPassword: string,
    newPassword: string,
  ): Promise<ChangePasswordOutcome> {
    const outcome = await authChangePassword(oldPassword, newPassword)
    if (outcome.ok) {
      backToGuest()
      clearIdentity()
      loginError.value = null
      securityError.value = null
    }
    return outcome
  }

  return {
    phase,
    userId,
    accountNumber,
    nickname,
    avatar,
    signature,
    lastUsername,
    loginPending,
    loginSubmitting,
    loginError,
    securityError,
    registeredUsername,
    init,
    resume,
    login,
    register,
    logout,
    changePassword,
    applyProfile,
  }
})
