/**
 * Vue 与 Tauri 的唯一通道。
 *
 * 组件里不允许直接 import @tauri-apps/api：换壳、在浏览器里 `npm run dev` 预览、
 * 或以后把某项能力改成 Rust 命令时，只有这一个文件要改。
 * 浏览器环境下所有窗口能力静默短路 —— 否则脱离 Tauri 打开页面会一路抛异常。
 */

import { invoke } from '@tauri-apps/api/core'
import { getCurrentWindow } from '@tauri-apps/api/window'

/** 是否运行在 Tauri 壳内。Tauri v2 会注入 `__TAURI_INTERNALS__`。 */
export function inTauri(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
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
