/**
 * 闪照的揭开态（T4.7–T4.9）。
 *
 * **明文只活在这一个 store 里**，而且只活一次：
 * - 揭开时从 Rust 命令的返回值拿明文 / 图片 data URL，放进来；
 * - 倒计时结束、切会话、组件卸载、揭开另一条 —— 任意一条都要立刻焚毁并置空。
 *
 * 为什么必须"揭开新的先烧旧的"：AES 的承诺是"看一次就没"，如果允许同时揭开两条，
 * 上一条的明文就会一直躺在内存里直到用户手动关掉，而界面上它已经"看过了"。
 *
 * 依赖：只依赖 `api/tauri.ts`。气泡组件读这里的 `isRevealing` / `remaining`。
 */

import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import {
  burnMessage,
  onPeerlineEvent,
  purgeExpiredBurns,
  revealBurnImage,
  revealBurnText,
  type BurnedPayload,
} from '../api/tauri'

/** 图片闪照的兜底倒计时：按住不放也会在 10 秒后焚毁。 */
const IMAGE_REVEAL_SEC = 10

/** 揭开失败的原因（气泡据此显示"已销毁"或"已损坏"）。 */
export interface BurnFailure {
  msgId: string
  code: string
  message: string
}

export const useBurnStore = defineStore('burn', () => {
  /** 正在揭开的消息 id。 */
  const activeId = ref<string | null>(null)
  /** 明文（文字闪照）。 */
  const text = ref<string | null>(null)
  /** 图片 data URL（图片闪照）。 */
  const imageUrl = ref<string | null>(null)
  /** 剩余秒数。 */
  const remaining = ref(0)
  /** 最近一次揭开失败的消息。 */
  const failure = ref<BurnFailure | null>(null)
  /** 焚毁未能彻底删除时的提示（不吞掉）。 */
  const warning = ref<string | null>(null)

  let timer: ReturnType<typeof setInterval> | null = null

  /** 当前揭开的内容类型（`null` = 没在揭开）。 */
  const revealingKind = computed<'text' | 'image' | null>(() => {
    if (activeId.value === null) return null
    if (text.value !== null) return 'text'
    if (imageUrl.value !== null) return 'image'
    return null
  })

  /** 这条消息是否正处于揭开态。 */
  function isRevealing(msgId: string): boolean {
    return activeId.value === msgId && revealingKind.value !== null
  }

  function clearTimer(): void {
    if (timer !== null) {
      clearInterval(timer)
      timer = null
    }
  }

  /** 清掉内存里的明文与倒计时（不碰数据库）。 */
  function forget(): void {
    clearTimer()
    activeId.value = null
    text.value = null
    imageUrl.value = null
    remaining.value = 0
  }

  /**
   * 焚毁一条闪照。库里的状态由后端改，这里只负责清内存并提示失败。
   *
   * 焚毁调用必须是"尽力而为但要说清"：库改了而文件没删时，
   * 界面要显示"未能彻底删除"，不能当成功（protocol §8.4）。
   */
  async function burn(msgId: string): Promise<void> {
    // 先清内存再等网络：明文在等待期间多留一分钟都不行。
    if (activeId.value === msgId) forget()

    const result = await burnMessage(msgId)
    if (!result.ok) {
      warning.value = result.message ?? '闪照未能彻底删除，请稍后重试'
      return
    }
    if (result.code === 'cleanup_failed') {
      warning.value = result.message ?? '闪照已标记销毁，但磁盘密文未能删除'
    }
  }

  /** 倒计时：每秒减一，到 0 焚毁。 */
  function startTimer(msgId: string): void {
    clearTimer()
    timer = setInterval(() => {
      remaining.value -= 1
      if (remaining.value <= 0) {
        clearTimer()
        void burn(msgId)
      }
    }, 1000)
  }

  /**
   * 揭开一条闪照。
   *
   * `msgType` 是消息的 `type`（`text` / `image`），决定走哪个命令。
   * 失败时**不焚毁**：解密失败说明密文本来就坏了，烧掉之后用户只会看到
   * "已销毁"，反而看不出是"坏了"。
   */
  async function reveal(msgId: string, msgType: string): Promise<void> {
    // 同时只允许一条：先把上一条烧掉，避免两份明文同时在内存里。
    if (activeId.value !== null && activeId.value !== msgId) {
      await burn(activeId.value)
    }

    failure.value = null
    warning.value = null

    if (msgType === 'image') {
      const result = await revealBurnImage(msgId)
      if (!result.ok) {
        failure.value = {
          msgId,
          code: result.code ?? 'decrypt_failed',
          message: result.code === 'burned' ? '消息已销毁' : '闪照已损坏',
        }
        return
      }
      if (!result.dataUrl) {
        failure.value = { msgId, code: 'decrypt_failed', message: '闪照已损坏' }
        return
      }

      activeId.value = msgId
      imageUrl.value = result.dataUrl
      remaining.value = IMAGE_REVEAL_SEC
      startTimer(msgId)
      return
    }

    const result = await revealBurnText(msgId)
    if (!result.ok) {
      failure.value = {
        msgId,
        code: result.code ?? 'decrypt_failed',
        message:
          result.code === 'burned'
            ? '消息已销毁'
            : result.code === 'missing_key'
              ? '闪照已损坏'
              : (result.message ?? '闪照打不开'),
      }
      return
    }

    if (typeof result.content !== 'string') {
      failure.value = { msgId, code: 'decrypt_failed', message: '闪照已损坏' }
      return
    }

    activeId.value = msgId
    text.value = result.content
    remaining.value = result.revealSec ?? 5
    startTimer(msgId)
  }

  /**
   * 离开当前会话 / 关闭窗口前调用：正在揭开的那条立即焚毁。
   *
   * 这是最容易漏的一条——"切走会话就把明文留在内存里"，
   * 而用户以为它已经销毁了。
   */
  async function stop(): Promise<void> {
    if (activeId.value === null) return
    const id = activeId.value
    await burn(id)
  }

  /** 注册事件监听。App 启动时调用一次。 */
  let wired = false
  async function init(): Promise<void> {
    if (wired) return
    wired = true

    // 另一个窗口焚毁了同一条：本窗口的揭开态也要收掉。
    await onPeerlineEvent('burn:burned', (payload) => {
      const data = payload as BurnedPayload | null
      if (!data?.msgId) return
      if (activeId.value === data.msgId) forget()
    })

    // 登录后跑一次过期清理（24h 未查看 + 上次没删干净的）。
    await onPeerlineEvent('auth:login_result', (payload) => {
      const data = payload as { ok: boolean }
      if (!data.ok) {
        forget()
        failure.value = null
        return
      }

      void purgeExpiredBurns().then((result) => {
        if (result.failed > 0) {
          // 只记日志：这是后台维护动作，不打断用户。
          console.warn(`[peerline] 闪照清理：${result.failed} 条未能清理，下次启动重试`)
        }
      })
    })
  }

  return {
    activeId,
    text,
    imageUrl,
    remaining,
    failure,
    warning,
    revealingKind,
    isRevealing,
    reveal,
    burn,
    stop,
    init,
  }
})
