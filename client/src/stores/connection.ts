/**
 * 连接状态。
 *
 * 只保留界面要显示的东西：状态、往返毫秒、指纹、错误码。
 * 原始错误串留给 `title` 提示，不铺在界面上——用户不需要看 rustls 的 Debug 输出。
 *
 * T0.8 是"单次探测"：连上、验指纹、量 RTT、断开。
 * M1 起改为常驻连接与自动重连，届时 `connect` 内部换成事件驱动的会话，
 * 界面这一层的字段不用动。
 */

import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import { pingServer, type PingResult } from '../api/tauri'

export type ConnectionStatus = 'idle' | 'connecting' | 'connected' | 'failed'

/** 默认服务端地址。M4 的设置页会把它变成可配置项。 */
export const DEFAULT_SERVER = '127.0.0.1:9000'

export const useConnectionStore = defineStore('connection', () => {
  const addr = ref(DEFAULT_SERVER)
  const status = ref<ConnectionStatus>('idle')
  const rttMs = ref<number | null>(null)
  const fingerprint = ref<string | null>(null)
  const errorCode = ref<string | null>(null)
  const errorText = ref<string | null>(null)

  /** 瞬时提示（首次记录指纹 / 失败原因），几秒后自动消失。 */
  const notice = ref<string | null>(null)
  let noticeTimer: ReturnType<typeof setTimeout> | undefined

  const label = computed(() => {
    switch (status.value) {
      case 'connecting':
        return '连接中…'
      case 'connected':
        return `已连接 · ${rttMs.value ?? 0} ms`
      case 'failed':
        // 安全校验失败与普通连不上必须分开说：前者是"这个服务端不可信"，后者是"没连上"
        return errorCode.value === 'tls_fingerprint_mismatch' ? '安全校验失败' : '连接失败'
      default:
        return '未连接'
    }
  })

  function flash(text: string): void {
    notice.value = text
    if (noticeTimer) clearTimeout(noticeTimer)
    noticeTimer = setTimeout(() => {
      notice.value = null
    }, 6000)
  }

  function friendlyError(code: string | undefined, raw: string | undefined): string {
    switch (code) {
      case 'tls_fingerprint_mismatch':
        return '安全校验失败：服务端指纹与记录不一致'
      case 'network':
        return '连不上服务端，确认服务已启动'
      case 'timeout':
        return '连接超时，检查地址与网络'
      case 'trust_storage':
        return '信任记录读取失败，请检查数据目录'
      case 'tls_handshake':
        return 'TLS 握手失败'
      case 'not_in_tauri':
        return '当前不在桌面外壳内运行'
      case 'invoke_failed':
        return '后台调用失败，详情见日志'
      default:
        return raw ?? '连接失败'
    }
  }

  async function connect(target: string = addr.value): Promise<void> {
    // 连点两下不叠两次探测：状态已经是 connecting 就直接忽略
    if (status.value === 'connecting') return

    addr.value = target
    status.value = 'connecting'
    errorCode.value = null
    errorText.value = null
    notice.value = null

    // invoke 失败会 reject（命令 panic、序列化出错、命令未注册）。不接住的话
    // 状态会永远停在 connecting，按钮永久禁用，看起来像卡死。
    let result: PingResult
    try {
      result = await pingServer(target)
    } catch (err) {
      status.value = 'failed'
      errorCode.value = 'invoke_failed'
      errorText.value = err instanceof Error ? err.message : String(err)
      flash('后台调用失败，详情见日志')
      return
    }

    if (result.ok) {
      status.value = 'connected'
      rttMs.value = result.rtt_ms ?? null
      fingerprint.value = result.fingerprint ?? null
      if (result.first_seen) {
        flash(`已记录服务端指纹 ${(result.fingerprint ?? '').slice(0, 8)}`)
      }
      return
    }

    status.value = 'failed'
    rttMs.value = null
    fingerprint.value = result.fingerprint ?? null
    errorCode.value = result.code ?? 'unknown'
    errorText.value = result.error ?? null
    flash(friendlyError(result.code, result.error))
  }

  return {
    addr,
    status,
    rttMs,
    fingerprint,
    errorCode,
    errorText,
    notice,
    label,
    connect,
  }
})
