/**
 * Vue 与 Tauri 的唯一通道。
 *
 * 组件里不允许直接 import @tauri-apps/api：换壳、在浏览器里 `npm run dev` 预览、
 * 或以后把某项能力改成 Rust 命令时，只有这一个文件要改。
 * 浏览器环境下所有窗口能力静默短路 —— 否则脱离 Tauri 打开页面会一路抛异常。
 */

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
