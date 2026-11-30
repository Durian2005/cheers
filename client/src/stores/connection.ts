/**
 * 连接状态（FR-C4 状态栏数据源）。
 *
 * M0 是"手动探测"：点状态栏做一次往返。M1 起数据源换成 T1.4 常驻会话的
 * `conn:state` / `conn:rtt` 事件——状态栏从"探测器"退回"仪表盘"，
 * 界面这一层的字段不变，只是来源改了。
 *
 * 四态与 Rust 侧 `ConnState`（snake_case 序列化）一一对应，不要在这里发明第五态。
 */

import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import { onPeerlineEvent } from '../api/tauri'

export type ConnectionStatus = 'offline' | 'connecting' | 'connected' | 'reconnecting'

/** 默认服务端地址。M4 的设置页会把它变成可配置项。 */
export const DEFAULT_SERVER = '127.0.0.1:9000'

export const useConnectionStore = defineStore('connection', () => {
  const addr = ref(DEFAULT_SERVER)
  const status = ref<ConnectionStatus>('offline')
  /** 最近一次登录往返毫秒数；未登录或断线时为 null。 */
  const rttMs = ref<number | null>(null)

  /** 瞬时提示（安全事件等），几秒后自动消失。 */
  const notice = ref<string | null>(null)
  let noticeTimer: ReturnType<typeof setTimeout> | undefined

  const label = computed(() => {
    switch (status.value) {
      case 'connecting':
        return '连接中…'
      case 'reconnecting':
        return '重连中…'
      case 'connected':
        return `已连接 · ${rttMs.value ?? 0} ms`
      default:
        return '未连接'
    }
  })

  function flash(text: string): void {
    notice.value = text
    if (noticeTimer) clearTimeout(noticeTimer)
    noticeTimer = setTimeout(() => {
      notice.value = null
    }, 8000)
  }

  function setState(state: unknown): void {
    // 只认四个已知值：未知值（版本不匹配的载荷）按 offline 处理，宁可保守不显示假在线
    if (
      state === 'offline' ||
      state === 'connecting' ||
      state === 'connected' ||
      state === 'reconnecting'
    ) {
      status.value = state
      if (state !== 'connected') rttMs.value = null
    } else {
      status.value = 'offline'
    }
  }

  /**
   * 注册事件监听。App 启动时调用一次；重复调用直接返回（Pinia store 是单例，
   * 但热重载会重建 setup，用标志位保证 listen 只挂一次）。
   */
  let wired = false
  async function init(): Promise<void> {
    if (wired) return
    wired = true

    await onPeerlineEvent('conn:state', setState)
    await onPeerlineEvent('conn:rtt', (payload) => {
      const rtt = (payload as { rttMs?: number } | null)?.rttMs
      if (typeof rtt === 'number') rttMs.value = rtt
    })
    // 安全事件也在这里闪一条：状态栏是全局的，登录页之外也要能看到
    await onPeerlineEvent('auth:tls_mismatch', () => {
      flash('安全校验失败：服务端指纹与记录不一致，已停止连接')
    })
    await onPeerlineEvent('auth:trust_broken', () => {
      flash('信任记录损坏，无法建立连接')
    })
  }

  return {
    addr,
    status,
    rttMs,
    notice,
    label,
    init,
  }
})
