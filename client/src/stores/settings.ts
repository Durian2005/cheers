/**
 * 本机设置：主题、字号、聊天背景、提示音、发送键（T4.5）。
 *
 * 三条边界：
 * - **不做第二份默认值**（决策 D10）。`value` 初值是 `null`，加载前不注入任何样式，
 *   CSS 的 `:root` 就是深色 13px —— 与 Rust 缺省一致，但业务判断一律以库里返回的值为准。
 * - **改动即写库**，没有"保存"按钮。先乐观应用让界面立刻响应，写失败用
 *   `settings_set` 带回的现值回滚（后端总是返回一份完整设置，前端不必自己记账）。
 * - **登出不清理**。设置属于本机偏好，换账号时登录后重新读自己的那份，
 *   两件事不矛盾：库按 `ownerId` 分开，内存不重置是为了登录页外观保持一致。
 *
 * 事件载荷形状见 `client/src-tauri/src/events.rs`：
 * `settings:changed` `{ settings: Settings }`。
 */

import { ref } from 'vue'
import { defineStore } from 'pinia'
import {
  onPeerlineEvent,
  settingsGet,
  settingsSet,
  type SendKey,
  type Settings,
  type SettingsPatch,
  type ThemeName,
} from '../api/tauri'

/** 字号基准（`--fs-md` 的像素值）。13px 对应 1.0 倍。设置页也引用它，避免 13 写三处。 */
export const BASE_FONT_SIZE = 13

/** 一次设置改动的可见结果。 */
export interface SettingsChangeResult {
  ok: boolean
  message?: string
  /** 失败项（`fontSize` 等），界面据此把错误挂到对应控件旁。 */
  field?: string
}

export const useSettingsStore = defineStore('settings', () => {
  /**
   * 当前设置。`null` = 还没加载（登录页首帧），此时界面用 CSS 缺省。
   * 名字用 `current` 而不是 `value`：Pinia 会把 ref 解包，`settings.value`
   * 读起来像在访问 ref 的 `.value`，很容易误判类型。
   */
  const current = ref<Settings | null>(null)

  /** 库不可用等整体性问题。界面上以一条内联提示呈现，不打断操作。 */
  const storageProblem = ref<string | null>(null)

  /** 正在写库（设置页用它禁用重复提交）。 */
  const saving = ref(false)

  /** 主题。`null` 时样式由 CSS 缺省（deep），组件不要据此做业务判断。 */
  const theme = ref<ThemeName | null>(null)

  /**
   * 发送键。加载前的一帧按 `Enter` 渲染 —— 只影响占位符与一次按键判断，
   * 而 `load()` 在登录成功事件里同步发起，用户碰不到这一帧。
   */
  function sendKey(): SendKey {
    return current.value?.sendKey ?? 'Enter'
  }

  /** 提示音开关。同样只在加载前的一帧取 `true`。 */
  function soundOn(): boolean {
    return current.value?.soundOn ?? true
  }

  /**
   * 把设置写到 DOM 上。只动三个东西：
   * `data-theme`（颜色）、`data-wallpaper`（聊天区背景）、`--fs-scale`（字号）。
   * 组件一个都不用改，主题与字号就是这么"即时生效"的。
   */
  function applyToDom(settings: Settings): void {
    const root = document.documentElement
    root.dataset.theme = settings.theme
    root.dataset.wallpaper = settings.wallpaper
    root.style.setProperty('--fs-scale', String(settings.fontSize / BASE_FONT_SIZE))
  }

  /** 读设置并应用。登录成功后调用。 */
  async function load(): Promise<void> {
    const reply = await settingsGet()
    current.value = reply.settings
    theme.value = reply.settings.theme
    applyToDom(reply.settings)
    storageProblem.value = reply.ok ? null : (reply.message ?? '设置暂时不可用')
  }

  /**
   * 改一项或几项。乐观更新 + 失败回滚。
   *
   * 并发保护：`saving` 期间直接拒绝第二次写入。字号滑条会连续触发 change，
   * 两个写入交错时"后发的先到"会让界面与库里的值不一致。
   */
  async function update(patch: SettingsPatch): Promise<SettingsChangeResult> {
    if (saving.value) return { ok: false, message: '上一次修改还在保存' }

    const previous = current.value
    if (previous) {
      const optimistic: Settings = { ...previous, ...patch }
      current.value = optimistic
      theme.value = optimistic.theme
      applyToDom(optimistic)
    }

    saving.value = true
    try {
      const reply = await settingsSet(patch)

      // 无论成功失败都以服务端返回的完整值为准：成功是落库后的值，
      // 失败是库里的现值——两种情况都比前端自己推算的可靠。
      current.value = reply.settings
      theme.value = reply.settings.theme
      applyToDom(reply.settings)
      storageProblem.value = null

      return { ok: reply.ok, message: reply.message, field: reply.field }
    } finally {
      saving.value = false
    }
  }

  /** 注册事件监听。App 启动时调用一次（标志位防热重载重复挂）。 */
  let wired = false
  async function init(): Promise<void> {
    if (wired) return
    wired = true

    // 登录成功 → 读本账号的设置；被踢回登录页时**不重置**（见文件头）。
    await onPeerlineEvent('auth:login_result', (payload) => {
      const data = payload as { ok: boolean }
      if (data.ok) void load()
    })

    // 多窗口同步：另一个窗口改了设置，这一扇跟着应用。
    // 只应用不写库，否则两个窗口会互相触发写入。
    await onPeerlineEvent('settings:changed', (payload) => {
      const data = payload as { settings?: Settings } | null
      if (!data?.settings) return
      current.value = data.settings
      theme.value = data.settings.theme
      applyToDom(data.settings)
    })
  }

  return {
    current,
    theme,
    saving,
    storageProblem,
    sendKey,
    soundOn,
    init,
    load,
    update,
  }
})
