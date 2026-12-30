/**
 * 好友域状态：列表、待处理申请、搜索结果。
 *
 * 职责：
 * - 持有好友列表与待处理申请，界面只读这里的派生值（`friendsSorted` / `pendingCount`）；
 * - 消费 `friend:*` 事件——申请到达、关系建立、好友上下线都是**推送**，不用界面轮询；
 * - 登录成功自动拉一次列表与待处理（覆盖离线期间到达的申请），登出/被踢自动清空。
 *
 * 排序是展示规则（在线优先、同状态按昵称），刻意放在 `friendsSorted` 派生值里，
 * 服务端只给数据（协议 §3.1 的同款决定：改排序不动协议）。
 * 事件载荷形状以 `client/src-tauri/src/events.rs` 头部清单为准。
 */

import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import {
  friendAccept,
  friendAdd,
  friendList,
  friendPendingList,
  friendReject,
  friendSearch,
  onPeerlineEvent,
  type FriendItem,
  type FriendOpReply,
  type PendingItem,
  type Relation,
  type SearchItem,
} from '../api/tauri'

/** 搜索结果一条（带关系标注，界面按它决定按钮形态）。 */
export interface SearchEntry extends SearchItem {
  /** 搜索关键词，用于在结果过期时（数据已刷新）作废显示。 */
  keyword: string
}

export const useFriendStore = defineStore('friend', () => {
  /** 好友列表（服务端顺序，展示排序看 `friendsSorted`）。 */
  const friends = ref<FriendItem[]>([])
  /** 待我处理的申请。 */
  const pending = ref<PendingItem[]>([])

  const loadingList = ref(false)
  const loadingPending = ref(false)

  /** 最近一次搜索的结果。新搜索会整组替换，不与历史混排。 */
  const searchEntries = ref<SearchEntry[]>([])
  const searchLoading = ref(false)
  /** 最近一次搜索失败的原因（连接断开/存储不可用）。非空时界面不得显示「没有找到」假阴性。 */
  const searchError = ref<string | null>(null)

  /** 把 invoke 抛出的字符串/Error 规整成可读文案：Tauri 的 Err(String) 拒给的是字符串。 */
  function errorText(err: unknown, fallback: string): string {
    if (typeof err === 'string' && err.trim()) return err
    if (err instanceof Error && err.message) return err.message
    return fallback
  }

  /** 红点数（FR-F5）。由 pending 派生，不单独存，避免两处状态对不上。 */
  const pendingCount = computed(() => pending.value.length)

  /** 展示排序：在线优先，同状态按昵称。 */
  const friendsSorted = computed<FriendItem[]>(() =>
    [...friends.value].sort((a, b) => {
      if (a.online !== b.online) return a.online ? -1 : 1
      return a.nickname.localeCompare(b.nickname, 'zh-Hans-CN')
    }),
  )

  async function loadFriends(): Promise<void> {
    loadingList.value = true
    try {
      const reply = await friendList()
      if (reply.ok) friends.value = reply.items
    } catch {
      // 拉取失败（如存储故障导致连接重连）保留现有列表，后台重连成功后会有新登录事件再拉；
      // 这里不往外抛，避免 `void loadFriends()` 变成未处理的 Promise 拒绝。
    } finally {
      loadingList.value = false
    }
  }

  async function loadPending(): Promise<void> {
    loadingPending.value = true
    try {
      const reply = await friendPendingList()
      if (reply.ok) pending.value = reply.items
    } catch {
      // 同 loadFriends：保留现有待处理列表，静默等下一次事件刷新。
    } finally {
      loadingPending.value = false
    }
  }

  /**
   * 搜索（FR-F1）。空关键词直接清空结果，不发起请求——
   * 搜索是高频输入框动作，每次击键都打一发网络请求没有必要。
   * 失败不抛异常：写入 `searchError` 由弹窗内联展示。
   */
  async function search(keyword: string): Promise<void> {
    const trimmed = keyword.trim()
    if (trimmed.length === 0) {
      searchEntries.value = []
      searchError.value = null
      return
    }

    searchLoading.value = true
    searchError.value = null
    try {
      const reply = await friendSearch(trimmed)
      if (reply.ok) {
        searchEntries.value = reply.items.map((item) => ({ ...item, keyword: trimmed }))
      } else {
        searchError.value = reply.message ?? '搜索失败，请稍后重试'
      }
    } catch (err) {
      searchEntries.value = []
      searchError.value = errorText(err, '搜索请求未送达，连接恢复后请重试')
    } finally {
      searchLoading.value = false
    }
  }

  /** 发送申请（FR-F2）。成功后刷新搜索结果的关系标注（「可添加」→「已申请」）。 */
  async function addFriend(toUserId: string, message: string): Promise<FriendOpReply> {
    try {
      const reply = await friendAdd(toUserId, message)
      if (reply.ok) {
        searchEntries.value = searchEntries.value.map((entry) =>
          entry.userId === toUserId ? { ...entry, relation: 'pending_out' as Relation } : entry,
        )
      }
      return reply
    } catch (err) {
      return { ok: false, message: errorText(err, '发送失败，请稍后重试') }
    }
  }

  /** 同意申请（FR-F3）。成功后该条从待处理移除，好友列表交给 `friend:added` 推送刷新。 */
  async function acceptPending(fromUserId: string): Promise<FriendOpReply> {
    try {
      const reply = await friendAccept(fromUserId)
      if (reply.ok) {
        pending.value = pending.value.filter((item) => item.fromUserId !== fromUserId)
      }
      return reply
    } catch (err) {
      return { ok: false, message: errorText(err, '操作失败，请稍后重试') }
    }
  }

  /** 拒绝申请（FR-F3）。不通知申请方；本地直接移除即可。 */
  async function rejectPending(fromUserId: string): Promise<FriendOpReply> {
    try {
      const reply = await friendReject(fromUserId)
      if (reply.ok) {
        pending.value = pending.value.filter((item) => item.fromUserId !== fromUserId)
      }
      return reply
    } catch (err) {
      return { ok: false, message: errorText(err, '操作失败，请稍后重试') }
    }
  }

  /** 登出 / 被踢回登录页时清空：换账号不得看到上一个账号的数据（FR-A3）。 */
  function clear(): void {
    friends.value = []
    pending.value = []
    searchEntries.value = []
    searchLoading.value = false
    searchError.value = null
    loadingList.value = false
    loadingPending.value = false
  }

  /** 注册事件监听。App 启动时调用一次（标志位防热重载重复挂 listen）。 */
  let wired = false
  async function init(): Promise<void> {
    if (wired) return
    wired = true

    // 登录成功 → 拉初始数据；被踢回登录页 → 清空。
    await onPeerlineEvent('auth:login_result', (payload) => {
      const data = payload as { ok: boolean }
      if (data.ok) {
        void loadFriends()
        void loadPending()
      } else {
        clear()
      }
    })

    // 收到申请 → 重新拉待处理列表。事件载荷没有 ts，
    // 本地拼一条会和时间排序打架，拉一次的成本远低于状态分叉。
    await onPeerlineEvent('friend:req', () => {
      void loadPending()
    })

    // 关系建立（自己同意 + 对方同意都会到达）→ 刷新好友列表。
    await onPeerlineEvent('friend:added', () => {
      void loadFriends()
    })

    // 上下线 → 本地改标记。列表里没有的人（理论上不该发生）忽略，下次拉列表补齐。
    await onPeerlineEvent('friend:presence', (payload) => {
      const data = payload as { userId: string; online: boolean }
      const target = friends.value.find((item) => item.userId === data.userId)
      if (target) target.online = data.online
    })

    // 好友改资料（FR-A4）→ 就地更新，不重新拉列表。
    // 服务端推的就是改后的完整值，重拉一次既慢又可能拿到推送前的旧快照。
    await onPeerlineEvent('friend:profile', (payload) => {
      const data = payload as {
        userId: string
        nickname: string
        avatar?: string | null
        signature?: string | null
      }
      const target = friends.value.find((item) => item.userId === data.userId)
      if (!target) return

      target.nickname = data.nickname
      target.avatar = data.avatar ?? undefined
      target.signature = data.signature ?? undefined
    })
  }

  return {
    searchError,
    friends,
    friendsSorted,
    pending,
    pendingCount,
    loadingList,
    loadingPending,
    searchEntries,
    searchLoading,
    init,
    loadFriends,
    loadPending,
    search,
    addFriend,
    acceptPending,
    rejectPending,
    clear,
  }
})
