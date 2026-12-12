/**
 * 消息域状态：会话列表、当前会话、消息分页、发送。
 *
 * 职责边界：
 * - 只经 `api/tauri.ts` 访问后端（AGENTS §4），组件不直接 `invoke`；
 * - 所有消息状态都挂在这里，不挂组件生命周期——切会话时另一条正在发送的消息
 *   状态必须继续更新（FR-M8），状态放组件里一切走就丢；
 * - 未读数以后端为准：收到消息时后端已 `$inc` 了摘要里的 `unread`，
 *   本地只做即时 +1 让红点立刻亮，下次 `loadConversations` 会覆盖成本地库的真值。
 *
 * 事件载荷形状见 `client/src-tauri/src/events.rs` 头部清单：
 * - `msg:new`    `{ peerId, message: StoredMessage }`
 * - `msg:status` `{ peerId, msgId, status }`
 */

import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import {
  clearAllMessages as apiClearAllMessages,
  conversations,
  deleteConversation as apiDeleteConversation,
  deleteMessage as apiDeleteMessage,
  ensureP2pSession,
  history,
  markRead,
  onPeerlineEvent,
  queuedCount,
  sendText,
  sendTyping,
  type ConversationSummary,
  type DeleteReply,
  type MessageKind,
  type MessageStatus,
  type StoredMessage,
} from '../api/tauri'
import { useFileStore } from './file'
import { useSettingsStore } from './settings'
import { playNotify } from '../audio'

/** 单页条数。太少要频繁翻页，太多首屏会卡。 */
const PAGE_SIZE = 50

/** 连续输入时两次 `TYPING` 的最小间隔（protocol §4.4）。 */
const TYPING_INTERVAL = 1500

/** 输入停手多久补一个 `isTyping:false`（protocol §4.4）。 */
const TYPING_IDLE = 2000

/**
 * 收到 `isTyping:true` 后多久没有新帧就当作停了（protocol §4.4）。
 *
 * 比对方的 `TYPING_IDLE` 多 1 秒：对端 2 秒补 `false`，这里 3 秒兜底，
 * 这样"对方正常停手"和"对方直接断线"都能在 3 秒内清掉，不会永久挂着"正在输入"。
 */
const TYPING_TTL = 3000

/**
 * 上次打开的会话（localStorage 键）。
 *
 * 只是界面偏好——掉电丢了也不影响任何数据，所以不放本地库；但它决定
 * "重载 / 重开之后聊天区是接回原来那段，还是空着"，差别全在观感上。
 * 会话本身能否打开仍以库里拉回来的列表为准（见 `restoreLastSession`）。
 */
const ACTIVE_KEY = 'cheers:active-peer'

function readLastActive(): string | null {
  try {
    return window.localStorage.getItem(ACTIVE_KEY)
  } catch {
    // 存储被禁用（企业策略/隐私设置）：接不回上次会话而已，不该让启动报错。
    return null
  }
}

function rememberActive(peerId: string | null): void {
  try {
    if (peerId) window.localStorage.setItem(ACTIVE_KEY, peerId)
    else window.localStorage.removeItem(ACTIVE_KEY)
  } catch {
    /* 同上：便利功能，写不进去就算了 */
  }
}

/** 一次发送的可见结果，界面按它决定气泡旁边显示什么。 */
export interface SendOutcomeView {
  ok: boolean
  code?: string
  message?: string
  msgId: string
  status: MessageStatus
}

export const useChatStore = defineStore('chat', () => {
  /** 会话列表（按最后消息时间倒序）。 */
  const list = ref<ConversationSummary[]>([])

  /** 当前打开的会话（对方 userId）；`null` 表示停在空状态。 */
  const activeId = ref<string | null>(null)

  /**
   * 已加载的消息，按 peerId 分组。
   *
   * 只放**已完整加载**的会话：没打开过的会话不塞半截数据进来，
   * 否则「打开会话」时要判断手里这份是完整的还是缺头的。
   */
  const messages = ref<Record<string, StoredMessage[]>>({})

  /** 每个会话是否还有更早的消息（用于显示「加载更早」）。 */
  const hasMore = ref<Record<string, boolean>>({})

  /**
   * 每个会话的历史是否**完整加载过**。
   *
   * 不能用「`messages[peerId]` 存在」来判断：收到的第一条消息会先在本地建起
   * 一个只有一条的数组，若把它当成"已加载"，打开会话时就不拉历史了——
   * 结果是聊天区只剩那一条，之前的记录凭空消失。
   */
  const loaded = ref<Record<string, boolean>>({})

  /** 正在加载历史 / 正在发送。 */
  const loadingHistory = ref(false)

  /** 待发条数（FR-M13）。只用于会话列表底部的提示。 */
  const queued = ref(0)

  const listLoading = ref(false)

  /**
   * 拉列表失败的原因码（`storage_unavailable` / `storage_error` / `not_logged_in`）。
   *
   * 有它，空列表才说得清"为什么空"：本地库没连上时列表本来就是空的，
   * 不提示的话用户看到的是「还没有会话」，和"记录被删光了"长得一模一样。
   */
  const listError = ref<string | null>(null)

  /** 当前会话的消息（升序）。 */
  const activeMessages = computed<StoredMessage[]>(() => {
    const id = activeId.value
    return id ? (messages.value[id] ?? []) : []
  })

  /**
   * 对端输入状态（`peerId` → 是否正在输入）。
   *
   * 只用于标题下的一行小字，**不进消息流、不落库**（protocol §4.4）。
   * 用对象整体替换而不是逐键赋值：`Record` 里新增键在 Vue 3 能追踪，
   * 但整体替换对读者更直白——"改了就换一份"没有隐式依赖。
   */
  const typing = ref<Record<string, boolean>>({})

  /** 接收侧的过期定时器。句柄不放 `ref`：定时器变化不该触发视图更新。 */
  const typingExpiry: Record<string, ReturnType<typeof setTimeout>> = {}

  /** 发送侧的节流时间戳与停手定时器。 */
  const typingSentAt: Record<string, number> = {}
  const typingIdle: Record<string, ReturnType<typeof setTimeout>> = {}

  /** 未读总数：底部导航红点用。 */
  const unreadTotal = computed(() =>
    list.value.reduce((sum, item) => sum + Math.max(0, item.unread), 0),
  )

  /** 会话列表按最后消息时间倒序。后端已排过，这里再排一次是为了本地新增会话即时归位。 */
  const listSorted = computed<ConversationSummary[]>(() =>
    [...list.value].sort((a, b) => b.lastMsgAt - a.lastMsgAt),
  )

  /**
   * 强制以服务端为准重载列表。
   *
   * 删除类操作必须走这条，不能走 [`loadConversations`]：那边为了「消息事件先到、拉取后到」
   * 按 `lastMsgAt` 取较大者合并，而删除会让 `lastMsgAt` **倒退**——
   * 合并时旧的（已被删掉的）摘要反而赢，界面就会继续显示已删内容，像没删干净。
   */
  async function reloadConversations(): Promise<void> {
    listLoading.value = true
    try {
      const reply = await conversations()
      if (reply.ok) {
        list.value = reply.items
        listError.value = null
      } else {
        listError.value = reply.code ?? 'storage_error'
      }
    } finally {
      listLoading.value = false
    }
  }

  async function loadConversations(): Promise<void> {
    listLoading.value = true
    try {
      const reply = await conversations()
      if (reply.ok) {
        list.value = mergeSummaries(list.value, reply.items)
        listError.value = null
      } else {
        listError.value = reply.code ?? 'storage_error'
      }
    } finally {
      listLoading.value = false
    }
  }

  /**
   * 登录成功 / 界面重载恢复时走这条：先拉列表，再把上次打开的会话接回来。
   *
   * 少了后半句，刷新之后聊天区会停在空状态——明明左边的会话都还在，
   * 用户却得再点一次。只在列表里确实存在时才打开：会话被删、或换了账号登录时，
   * 留着那个 peerId 会让 `activeId` 指向一条不存在的会话。
   */
  async function restoreLastSession(): Promise<void> {
    await loadConversations()

    const last = readLastActive()
    if (last && list.value.some((item) => item.peerId === last)) {
      await open(last)
    }
  }

  /**
   * 打开会话：设当前会话、清未读、按需加载历史。
   *
   * 历史只在第一次打开时拉；之后由 `msg:new` 增量维护，
   * 每次切换都重拉会让「刚发的消息闪一下再回来」。
   */
  async function open(peerId: string): Promise<void> {
    if (!peerId) return
    activeId.value = peerId
    rememberActive(peerId)

    // 本地先清零让红点立刻消失，后端清零是异步的（失败也不回滚：
    // 红点没清掉比打不开会话更烦人，下次进会话会再清一次）。
    const target = list.value.find((item) => item.peerId === peerId)
    if (target) target.unread = 0
    void markRead(peerId)

    if (!loaded.value[peerId]) {
      await loadHistory(peerId)
    }
  }

  /** 关闭当前会话，回到空状态。 */
  function close(): void {
    activeId.value = null
    rememberActive(null)
  }

  /** 拉一页历史。`before` 为空时拉最新一页。 */
  async function loadHistory(peerId: string, before?: number): Promise<void> {
    loadingHistory.value = true
    try {
      const reply = await history(peerId, before, PAGE_SIZE)
      if (!reply.ok) return

      const items = reply.items
      // 与本地已有合并：本地可能有「打开前就收到的那几条」，直接覆盖会把它丢掉。
      // `dedupe` 顺带按时间升序排，所以向上翻页时旧的自动落到前面。
      const existing = messages.value[peerId] ?? []
      messages.value = { ...messages.value, [peerId]: dedupe([...items, ...existing]) }

      // 只有首屏（无游标）才算"历史完整加载过"；翻页不会改变这个判断。
      if (before === undefined) {
        loaded.value = { ...loaded.value, [peerId]: true }
      }

      // 不足一页说明到底了。
      hasMore.value = { ...hasMore.value, [peerId]: items.length === PAGE_SIZE }
    } finally {
      loadingHistory.value = false
    }
  }

  /** 加载更早的消息（顶部按钮）。 */
  async function loadMore(peerId: string): Promise<void> {
    const current = messages.value[peerId]
    if (!current || current.length === 0) return
    await loadHistory(peerId, current[0].ts)
  }

  /**
   * 发送一条文本。
   *
   * 先本地插入（`sending`）再调后端：后端要等对端 `ACK` 才返回，
   * 不先上屏的话用户按了 Enter 会有最长 10 秒的「什么也没发生」。
   * `msgId` 由这里生成并传给后端，随后到达的 `msg:status` 才能和气泡对上。
   */
  /** 对方是否正在输入当前会话。 */
  function isTyping(peerId: string | null): boolean {
    return peerId ? typing.value[peerId] === true : false
  }

  /** 收到 `msg:typing`：记下状态，并挂 3 秒兜底（对端可能来不及发 `false`）。 */
  function markTyping(peerId: string, isTypingNow: boolean): void {
    clearTimeout(typingExpiry[peerId])

    if (!isTypingNow) {
      delete typingExpiry[peerId]
      if (typing.value[peerId]) typing.value = { ...typing.value, [peerId]: false }
      return
    }

    typing.value = { ...typing.value, [peerId]: true }
    typingExpiry[peerId] = setTimeout(() => {
      delete typingExpiry[peerId]
      typing.value = { ...typing.value, [peerId]: false }
    }, TYPING_TTL)
  }

  /**
   * 本端在输入框敲了一下：节流后告诉对端，并重置停手定时器。
   *
   * `hasContent=false`（用户把输入框清空、或消息已发出）立刻补 `false`，
   * 不等 2 秒——"清空了还在显示正在输入"是最容易被抓到的假提示。
   */
  function pingTyping(peerId: string, hasContent: boolean): void {
    if (!hasContent) {
      stopTyping(peerId)
      return
    }

    const now = Date.now()
    if (now - (typingSentAt[peerId] ?? 0) >= TYPING_INTERVAL) {
      typingSentAt[peerId] = now
      void sendTyping(peerId, true)
    }

    clearTimeout(typingIdle[peerId])
    typingIdle[peerId] = setTimeout(() => stopTyping(peerId), TYPING_IDLE)
  }

  /** 声明本端已停止输入。没发过 `true` 就不发 `false`，少一帧无用流量。 */
  function stopTyping(peerId: string): void {
    clearTimeout(typingIdle[peerId])
    delete typingIdle[peerId]

    if (typingSentAt[peerId] === undefined) return
    delete typingSentAt[peerId]
    void sendTyping(peerId, false)
  }

  /**
   * 发送前确保直连。
   *
   * 「双端同时发起」不再需要在这里重试：两条连接都会建起来，后端按 id 定序收敛成
   * 一条，前端拿到的永远是「连上了」。以前那个 400 ms 重试是给旧的自弃式去重打的补丁，
   * 病根拔掉后它只会让发送慢一拍。
   *
   * 只把 `offline` 当"可以继续"：那种情况后端会进离线队列，是正常路径。
   */
  function linkForSend(peerId: string) {
    return ensureP2pSession(peerId)
  }

  async function send(
    peerId: string,
    content: string,
    burn = false,
  ): Promise<SendOutcomeView> {
    const text = content.replace(/\r\n/g, '\n')
    const msgId = newMsgId()
    const ts = Date.now()

    // 闪照：本地气泡也不放原文（发出即焚）——它只显示"已发送（不可查看）"，
    // 而明文已经在 `sendText` 的参数里交给后端发出去了。
    const optimistic: StoredMessage = {
      msgId,
      convId: peerId,
      direction: 'out',
      content: burn ? '' : text,
      ts,
      status: 'sending',
      ...(burn
        ? { burnMeta: { burnedAt: undefined, revealSec: undefined, enc: undefined } }
        : {}),
    }

    pushMessage(peerId, optimistic)
    touchLocalSummary(peerId, ts, burn ? '[闪照]' : preview(text), 0)

    // 对方不在线时 `ensureP2pSession` 会失败（`offline`），但后端会把它排队，
    // 所以这种情况继续走发送：排队是正常路径，不是错误。
    const link = await linkForSend(peerId)
    if (!link.ok && link.code !== 'offline') {
      applyStatus(peerId, msgId, 'failed')
      return {
        ok: false,
        code: link.code,
        message: link.message,
        msgId,
        status: 'failed',
      }
    }

    const reply = await sendText(peerId, text, msgId, burn)

    if (reply.status) applyStatus(peerId, msgId, reply.status)

    const status: MessageStatus = reply.status ?? (reply.ok ? 'delivered' : 'failed')
    if (status === 'queued') {
      void refreshQueued()
    }

    return {
      ok: reply.ok,
      code: reply.code,
      message: reply.message,
      msgId,
      status,
    }
  }

  /** 重发一条失败的消息（沿用同一个 msgId，去重索引会拦下重复插入）。 */
  async function resend(message: StoredMessage): Promise<void> {
    // 闪照没有原文可重发（发出即焚）。界面上也不该出现这个按钮，
    // 这里再挡一次是因为"重发"是可被别处调用的公开方法。
    if (message.burnMeta) return

    const peerId = message.convId
    applyStatus(peerId, message.msgId, 'sending')

    const link = await linkForSend(peerId)
    if (!link.ok && link.code !== 'offline') {
      applyStatus(peerId, message.msgId, 'failed')
      return
    }

    const reply = await sendText(peerId, message.content, message.msgId)
    if (reply.status) applyStatus(peerId, message.msgId, reply.status)
  }

  /** 刷新待发条数。 */
  async function refreshQueued(): Promise<void> {
    queued.value = await queuedCount()
  }

  /** 本地插入一条消息（去重后按时间排序）。 */
  function pushMessage(peerId: string, message: StoredMessage): void {
    const existing = messages.value[peerId]
    if (existing === undefined) {
      // 这个会话还没加载过：有连接却从没打开过，说明是新会话。
      // 直接以这条起头；`loaded` 仍为 false，所以点进去还会拉一次历史，
      // 这条只是让列表与聊天区立刻有东西看。`hasMore` 标 true 是给
      // "历史拉回来只有更早的一页"留个往上翻的入口。
      messages.value = { ...messages.value, [peerId]: [message] }
      hasMore.value = { ...hasMore.value, [peerId]: true }
      return
    }

    if (existing.some((item) => item.msgId === message.msgId)) return

    // 绝大多数消息是追加；补发历史可能落在中间，插进去再排序以保证顺序正确。
    const next = [...existing, message].sort((a, b) => a.ts - b.ts || a.msgId.localeCompare(b.msgId))
    messages.value = { ...messages.value, [peerId]: next }
  }

  /** 改一条消息的状态。找不到就忽略（例如会话没加载过）。 */
  function applyStatus(peerId: string, msgId: string, status: MessageStatus): void {
    const thread = messages.value[peerId]
    if (!thread) return

    const target = thread.find((item) => item.msgId === msgId)
    if (!target || target.status === status) return

    target.status = status
  }

  /**
   * 本地更新会话摘要。
   *
   * 后端也会更新（它是真源），这里只是让列表立刻反映出来——
   * 等 `loadConversations` 回来再刷新的话，用户会看到「消息在聊天区，
   * 列表里那条还写着上一条的内容」。
   */
  function touchLocalSummary(
    peerId: string,
    ts: number,
    previewText: string,
    unreadDelta: number,
  ): void {
    const index = list.value.findIndex((item) => item.peerId === peerId)

    if (index === -1) {
      list.value = [
        ...list.value,
        { peerId, lastMsgAt: ts, lastPreview: previewText, unread: Math.max(0, unreadDelta) },
      ]
      return
    }

    const target = list.value[index]
    // 预览只许被"更新的那条"覆盖：补发的旧消息 `ts` 更早，若照样写预览，
    // 列表会变成"时间最新、内容是旧的"，看起来就像记录乱序。
    const isNewest = ts >= target.lastMsgAt
    target.lastMsgAt = Math.max(target.lastMsgAt, ts)
    if (isNewest) target.lastPreview = previewText
    target.unread = Math.max(0, target.unread + unreadDelta)
  }

  /** 登出 / 被踢回登录页时清空。换账号不得看到上一个账号的会话（FR-A3）。 */
  /**
   * 删除一条消息（本机副本）。
   *
   * 成功后**就地**从缓存里摘掉，不重拉整段历史：重拉会让滚动位置跳到顶部，
   * 而用户此刻只是删了眼前这一条。会话摘要仍由后端重算，所以列表要刷新一次。
   */
  async function deleteMessage(peerId: string, msgId: string): Promise<DeleteReply> {
    const reply = await apiDeleteMessage(msgId)
    if (reply.ok) {
      const items = messages.value[peerId]
      if (items) {
        messages.value[peerId] = items.filter((item) => item.msgId !== msgId)
      }
      await reloadConversations()
    }
    return reply
  }

  /** 删除整个会话（本机副本）：缓存、当前会话与列表摘要一起清。 */
  async function deleteConversation(peerId: string): Promise<DeleteReply> {
    const reply = await apiDeleteConversation(peerId)
    if (reply.ok) {
      delete messages.value[peerId]
      if (activeId.value === peerId) {
        close()
      }
      await reloadConversations()
    }
    return reply
  }

  /** 清空本机全部聊天记录。好友与设置不受影响。 */
  async function clearAllMessages(): Promise<DeleteReply> {
    const reply = await apiClearAllMessages()
    if (reply.ok) {
      messages.value = {}
      close()
      await reloadConversations()
    }
    return reply
  }

  function clear(): void {
    // 登出/掉线：所有定时器都要停，否则 3 秒后那份回调还会往空列表里写状态。
    for (const handle of Object.values(typingExpiry)) clearTimeout(handle)
    for (const handle of Object.values(typingIdle)) clearTimeout(handle)
    for (const key of Object.keys(typingExpiry)) delete typingExpiry[key]
    for (const key of Object.keys(typingIdle)) delete typingIdle[key]
    for (const key of Object.keys(typingSentAt)) delete typingSentAt[key]

    typing.value = {}
    list.value = []
    activeId.value = null
    // 登出/被踢：下次登录不该自动打开上一个人的会话。
    rememberActive(null)
    messages.value = {}
    hasMore.value = {}
    loaded.value = {}
    queued.value = 0
    loadingHistory.value = false
    listLoading.value = false
    listError.value = null
  }

  /** 注册事件监听。App 启动时调用一次（标志位防热重载重复挂）。 */
  let wired = false
  async function init(): Promise<void> {
    if (wired) return
    wired = true

    await onPeerlineEvent('auth:login_result', (payload) => {
      const data = payload as { ok: boolean }
      if (data.ok) {
        // 拉列表 + 接回上次的会话。这条路径同时覆盖"首次登录"与"界面重载恢复"。
        void restoreLastSession()
        void refreshQueued()
      } else {
        clear()
      }
    })

    // 收到一条消息：落进对应会话，并维护摘要与红点。
    await onPeerlineEvent('msg:new', (payload) => {
      const data = payload as { peerId: string; message: StoredMessage }
      if (!data?.peerId || !data.message) return

      pushMessage(data.peerId, data.message)

      // 消息到了：对方必然已经停手。不等 3 秒兜底，否则标题栏会在新消息下面
      // 继续显示"正在输入"——看起来像对方还在打字，实际话已经发完了。
      if (data.message.direction === 'in') markTyping(data.peerId, false)

      const isActive = activeId.value === data.peerId
      touchLocalSummary(
        data.peerId,
        data.message.ts,
        previewOfMessage(data.message),
        isActive ? 0 : 1,
      )

      // 只在**收到**消息时响：自己发出去的消息响一声会让人以为发失败了。
      // 开关关掉时连合成都跳过（见 audio.ts 的约定），所以在调用前判断。
      if (data.message.direction === 'in' && useSettingsStore().soundOn()) {
        playNotify()
      }

      // 正在看这个会话：后端已经 +1 了，立刻清掉，否则切走再回来红点会复现。
      if (isActive) void markRead(data.peerId)
    })

    // 好友下线：输入状态必须立刻清。3 秒兜底只兜"对端没来得及发 false"，
    // 而离线这件事本身是确定的，等到兜底过期反而像卡住。
    await onPeerlineEvent('friend:presence', (payload) => {
      const data = payload as { userId?: string; online?: boolean }
      if (data?.userId && data.online === false) markTyping(data.userId, false)
    })

    // 对端输入状态（protocol §4.4）：只做一行小字，不落库、不计数。
    await onPeerlineEvent('msg:typing', (payload) => {
      const data = payload as { peerId?: string; isTyping?: boolean }
      if (!data?.peerId) return
      markTyping(data.peerId, data.isTyping === true)
    })

    // 状态变化：发送中 → 已送达 / 失败；离线补发成功也走这条。
    await onPeerlineEvent('msg:status', (payload) => {
      const data = payload as { peerId: string; msgId: string; status: MessageStatus }
      if (!data?.peerId || !data.msgId) return
      applyStatus(data.peerId, data.msgId, data.status)
    })

    // 文件域事件（T4.4）：终态写回本地消息的 fileMeta，卡片就会跟着变。
    await useFileStore().bindEvents(patchMessage)

    // 闪照焚毁（T4.7–T4.9）：后端已经把库里改成"只剩占位"，
    // 本地气泡也要立刻切到"已销毁"，并把解密材料清掉——
    // 留着 `enc` 会让界面在下次刷新时又显示成"可揭开"。
    await onPeerlineEvent('burn:burned', (payload) => {
      const data = payload as { msgId?: string } | null
      if (!data?.msgId) return
      patchMessage(data.msgId, (message) => {
        if (!message.burnMeta) return
        message.burnMeta = {
          ...message.burnMeta,
          burnedAt: message.burnMeta.burnedAt ?? Date.now(),
          enc: undefined,
        }
        message.content = ''
        message.status = 'burned'
      })
    })
  }

  /** 按 msgId 在所有会话里找到消息并就地修改（file:state 终态的落点）。 */
  function patchMessage(msgId: string, mutate: (msg: StoredMessage) => void): void {
    for (const items of Object.values(messages.value)) {
      const target = items.find((item) => item.msgId === msgId)
      if (target) {
        mutate(target)
        return
      }
    }
  }

  /** 会话列表摘要：闪照写 `[闪照]`，文本取正文，文件/图片用前缀形态（FR-M1、FR-FL8、FR-B10）。 */
  function previewOfMessage(message: StoredMessage): string {
    // 闪照摘要不能带任何内容线索（正文、文件名都不行）——摘要会被展示在
    // 锁屏预览、列表里，而这正是闪照要防的位置。
    if (message.burnMeta) return '[闪照]'

    if (message.msgType === 'file' || message.msgType === 'image') {
      const prefix = message.msgType === 'image' ? '[图片]' : '[文件]'
      return `${prefix} ${message.fileMeta?.name ?? ''}`.trim()
    }
    return preview(message.content)
  }

  /** 本地先上屏一条文件卡片（发送受理成功后，进度由事件驱动）。 */
  function appendLocalFile(
    peerId: string,
    card: {
      msgId: string
      ts: number
      name: string
      size: number
      fileId: number
      msgType: MessageKind
      burn?: boolean
    },
  ): void {
    const items = messages.value[peerId] ?? (messages.value[peerId] = [])
    items.push({
      msgId: card.msgId,
      convId: peerId,
      direction: 'out',
      content: '',
      ts: card.ts,
      status: 'sending',
      msgType: card.msgType,
      ...(card.burn ? { burnMeta: {} } : {}),
      fileMeta: {
        name: card.name,
        size: card.size,
        sha256: '',
        chunkSize: 65536,
        fileId: card.fileId,
        state: 'offered',
        transferred: 0,
      },
    })

    touchLocalSummary(
      peerId,
      card.ts,
      card.burn
        ? '[闪照]'
        : previewOfMessage({
            msgId: card.msgId,
            convId: peerId,
            direction: 'out',
            content: '',
            ts: card.ts,
            status: 'sending',
            msgType: card.msgType,
            fileMeta: {
              name: card.name,
              size: card.size,
              sha256: '',
              chunkSize: 65536,
              fileId: card.fileId,
              state: 'offered',
              transferred: 0,
            },
          }),
      0,
    )
  }

  return {
    list,
    listSorted,
    typing,
    activeId,
    activeMessages,
    messages,
    hasMore,
    loaded,
    loadingHistory,
    listLoading,
    listError,
    queued,
    unreadTotal,
    init,
    loadConversations,
    open,
    close,
    loadMore,
    send,
    isTyping,
    pingTyping,
    stopTyping,
    appendLocalFile,
    resend,
    refreshQueued,
    deleteMessage,
    deleteConversation,
    clearAllMessages,
    clear,
  }
})

/** 去掉重复 msgId（重传 / 分页边界都可能撞），保持时间升序。 */
function dedupe(items: StoredMessage[]): StoredMessage[] {
  const seen = new Set<string>()
  const result: StoredMessage[] = []

  for (const item of items) {
    if (seen.has(item.msgId)) continue
    seen.add(item.msgId)
    result.push(item)
  }

  // `ts` 相同（同一毫秒内两条）时按 msgId 定序：否则每次重载都可能换个顺序，
  // 看起来就是"消息自己乱跳"。
  return result.sort((a, b) => a.ts - b.ts || a.msgId.localeCompare(b.msgId))
}

/**
 * 把「刚从库里读出来的会话列表」与「本地已有的」合并。
 *
 * 不能直接覆盖：登录成功会立刻拉一次列表，而同时可能正有一条消息在路上。
 * 后端那次读取拿到的可能是**这条消息落库之前**的快照，
 * 直接覆盖会把刚上屏的消息与未读一起冲掉——现象是「消息在聊天区，列表里没有」，
 * 而且是概率性的，取决于两次请求谁先到。
 *
 * 取舍规则用 `lastMsgAt` 判定新旧：本地更新说明本地已经收到更晚的消息，
 * 那么这条的预览与未读都以本地为准；否则以库里为准（那是真源）。
 */
function mergeSummaries(
  local: ConversationSummary[],
  remote: ConversationSummary[],
): ConversationSummary[] {
  const byPeer = new Map(remote.map((item) => [item.peerId, item]))

  for (const item of local) {
    const fromDb = byPeer.get(item.peerId)
    if (!fromDb || item.lastMsgAt > fromDb.lastMsgAt) {
      byPeer.set(item.peerId, item)
    }
  }

  return [...byPeer.values()].sort((a, b) => b.lastMsgAt - a.lastMsgAt)
}

/** 摘要文本：压平换行并截断（与后端 `preview_of` 同口径，40 字符）。 */
function preview(content: string): string {
  const flat = content.replace(/\s*\n+\s*/g, ' ')
  return Array.from(flat).slice(0, 40).join('')
}

/**
 * 生成消息 id。
 *
 * 优先用 `crypto.randomUUID()`（WebView2 支持）；老环境退回手工拼的 v4。
 * 必须有降级路径：`randomUUID` 在非安全上下文里不存在，而打包后的页面
 * 协议是 `tauri://`，不同 Tauri 版本对这个的判断并不一致。
 */
function newMsgId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID()
  }

  const bytes = new Uint8Array(16)
  crypto.getRandomValues(bytes)
  bytes[6] = (bytes[6] & 0x0f) | 0x40
  bytes[8] = (bytes[8] & 0x3f) | 0x80

  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('')
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`
}
