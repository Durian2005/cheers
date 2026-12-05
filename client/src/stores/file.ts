/**
 * 文件传输域状态（T4.4）。
 *
 * 职责边界：
 * - 只经 `api/tauri.ts` 访问后端（AGENTS §4）；
 * - 以 `msgId` 为键——气泡 / 卡片的 identity 就是它，进度事件到达时
 *   不用查 `fileId → msgId` 的映射；
 * - 只放**在途**的传输态；终态写回 `chat.messages` 里的 `fileMeta.state`（持久），
 *   这里的条目随终态清除，避免越积越多。
 *
 * 事件载荷形状见 `client/src-tauri/src/events.rs`：
 * - `file:progress` `{ peerId, msgId, fileId, transferred, total, bps }`
 * - `file:state`    `{ peerId, msgId, fileId, state, reason?, localPath? }`
 *   （`localPath` 只在"本端接收完成"时出现，卡片靠它启用「打开文件夹」）
 */

import { onPeerlineEvent, type FileState, type StoredMessage } from '../api/tauri'
import { defineStore } from 'pinia'
import { reactive } from 'vue'

/** 一条在途传输的可见状态。 */
export interface TransferView {
  fileId: number
  peerId: string
  state: FileState
  transferred: number
  total: number
  /** 最近窗口的速率（字节/秒），只在接受/发送中显示。 */
  bps: number
  reason?: string
}

/** 协议 §4.3 的 reason → 界面文案。**集中一处**，模板里不许散落拼接。 */
export function fileReasonText(reason: string): string {
  switch (reason) {
    case 'canceled':
      return '已取消'
    case 'sha256_mismatch':
      return '文件校验失败，已丢弃'
    case 'disk_full':
      return '对方磁盘空间不足'
    case 'file_too_large':
      return '对方拒绝了超大文件'
    case 'protocol_violation':
      return '传输时序异常'
    case 'decrypt_failed':
      return '文件已损坏，无法解密'
    case 'timeout':
      return '对方长时间未响应'
    default:
      return `传输失败（${reason}）`
  }
}

export const useFileStore = defineStore('file', () => {
  /** 在途传输：`msgId` → 可见状态。 */
  const transfers = reactive<Record<string, TransferView>>({})

  /** 某条消息是否在途（卡片决定"用事件值还是用 fileMeta 值"）。 */
  function transferOf(msgId: string): TransferView | undefined {
    return transfers[msgId]
  }

  /**
   * 把终态写回消息本体（持久），并清掉在途条目。
   * `chat` store 的消息数组是响应式的：直接改 `fileMeta.state`，
   * 气泡就会跟着变，无需重新拉历史。
   */
  function applyState(
    payload: { msgId: string; state: FileState; reason?: string; localPath?: string },
    patch: (msgId: string, mutate: (msg: StoredMessage) => void) => void,
  ): void {
    patch(payload.msgId, (msg) => {
      if (msg.fileMeta) {
        msg.fileMeta.state = payload.state
        if (payload.reason !== undefined && payload.reason !== null) {
          msg.fileMeta.reason = payload.reason
        }
        // 接收完成的终态会带落盘路径：卡片上的「打开文件夹」依赖它。
        // 只写库不带过来的话，按钮要等重开会话才出现，用户会以为没做。
        if (payload.localPath) {
          msg.fileMeta.localPath = payload.localPath
        }
      }
    })

    const isFinal = payload.state !== 'offered' && payload.state !== 'transferring'
    if (isFinal) {
      delete transfers[payload.msgId]
    } else if (transfers[payload.msgId]) {
      transfers[payload.msgId].state = payload.state
      if (payload.reason !== undefined && payload.reason !== null) {
        transfers[payload.msgId].reason = payload.reason
      }
    }
  }

  /** 订阅文件域事件。登录后调用一次即可（组件卸载不取消：传输是全局状态）。 */
  async function bindEvents(
    patch: (msgId: string, mutate: (msg: StoredMessage) => void) => void,
  ): Promise<void> {
    await onPeerlineEvent('file:progress', (raw) => {
      const payload = raw as FileProgressRaw
      const view = transfers[payload.msgId]
      if (view) {
        view.transferred = payload.transferred
        view.total = payload.total
        view.bps = payload.bps
      } else {
        transfers[payload.msgId] = {
          fileId: payload.fileId,
          peerId: payload.peerId,
          state: 'transferring',
          transferred: payload.transferred,
          total: payload.total,
          bps: payload.bps,
        }
      }
    })

    await onPeerlineEvent('file:state', (raw) => {
      const payload = raw as FileStateRaw
      // 在途条目不存在时也登记终态：重启后收到的终态事件没有进度条可挂，
      // 但卡片的状态文案必须更新。
      if (!transfers[payload.msgId]) {
        transfers[payload.msgId] = {
          fileId: payload.fileId,
          peerId: payload.peerId,
          state: payload.state,
          transferred: 0,
          total: 0,
          bps: 0,
          reason: payload.reason,
        }
      }
      applyState(payload, patch)
    })
  }

  return { transfers, transferOf, bindEvents }
})

/** 事件的原始载荷形状（`onPeerlineEvent` 按 unknown 透传，这里窄化）。 */
interface FileProgressRaw {
  peerId: string
  msgId: string
  fileId: number
  transferred: number
  total: number
  bps: number
}

interface FileStateRaw {
  peerId: string
  msgId: string
  fileId: number
  state: FileState
  reason?: string
  localPath?: string
}
