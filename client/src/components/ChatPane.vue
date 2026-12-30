<script setup lang="ts">
/**
 * 会话区：消息气泡、时间分组、发送状态、输入区。
 *
 * 三条容易做错的地方，在下面代码里各自有注释：
 * - **中文输入法组词时按 Enter 不能发**（`compositionstart` / `compositionend`）。
 *   中文用户在候选词上按 Enter 是选词，误发会让人不敢打字。
 * - **`delivered` 不是「已读」**。`delivered` 是对端客户端确认收下；对方打开会话后
 *   回 `READ` 才升级为已读（protocol §4.5）。
 * - **状态挂在 store 上，不挂组件**。切到别的会话时，那条正在等 ACK 的消息
 *   仍然要能变成已送达（FR-M8）。
 */
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import { useAuthStore } from '../stores/auth'
import { useBurnStore } from '../stores/burn'
import { useChatStore } from '../stores/chat'
import { useFriendStore } from '../stores/friend'
import { useSettingsStore } from '../stores/settings'
import { pickFile, sendFile, sendReadReceipt, type StoredMessage } from '../api/tauri'
import FileCard from './FileCard.vue'
import AvatarBadge from './AvatarBadge.vue'
import BurnBubble from './BurnBubble.vue'
import EmptyState from './EmptyState.vue'
import TypingIndicator from './TypingIndicator.vue'

const auth = useAuthStore()
const chat = useChatStore()
const friend = useFriendStore()
const settings = useSettingsStore()
const burn = useBurnStore()

/** 输入框内容。 */
const draft = ref('')
/** 上一次发送失败的内联提示（超长、队列满等）。 */
const notice = ref('')
/** 中文输入法是否在组词。 */
const composing = ref(false)
/**
 * 下一条是否发闪照。
 *
 * 发送成功后自动关闭，**不记忆**上次状态：闪照是"这一条要阅后即焚"的决定，
 * 粘在一次性和长期偏好之间会让用户在下一条消息上误发。
 */
const burnMode = ref(false)

/**
 * 对方是否正在输入。
 *
 * 只有当前会话生效：别的会话在打字不该在这里亮（`isTyping` 按 peerId 查）。
 * 状态本身由 chat store 维护（3 秒兜底过期），组件不自己计时——
 * 组件被卸载时那份计时器就没人清了，会往已销毁的视图里写。
 */
const peerTyping = computed(() => chat.isTyping(chat.activeId))

const scroller = ref<HTMLElement | null>(null)
const inputEl = ref<HTMLTextAreaElement | null>(null)

const MAX_CHARS = 4000

/** 当前会话的对方资料。非好友时退化成 userId。 */
const peer = computed(() => {
  const id = chat.activeId
  if (!id) return null

  const profile = friend.friends.find((item) => item.userId === id)
  return {
    userId: id,
    nickname: profile?.nickname ?? id,
    avatar: profile?.avatar,
    online: profile?.online ?? false,
  }
})

/** 字符数（按码点数，与后端 `chars().count()` 同口径）。 */
const draftLength = computed(() => Array.from(draft.value).length)

/** 占位文案跟随发送键设置：写死一句话会在切到 Ctrl+Enter 后变成错误提示。 */
const placeholder = computed(() => {
  if (burnMode.value) return '这条将以闪照发送：对方看一次即焚'
  return settings.sendKey() === 'Ctrl+Enter'
    ? '输入消息，Ctrl+Enter 发送，Enter 换行'
    : '输入消息，Enter 发送，Ctrl+Enter 换行'
})

const tooLong = computed(() => draftLength.value > MAX_CHARS)

const canSend = computed(
  () => draft.value.trim().length > 0 && !tooLong.value && chat.activeId !== null,
)

/**
 * 给消息打上「要不要显示时间」的标记：与上一条间隔超过 5 分钟才显示，
 * 否则一屏里每行都顶着时间戳，密度太高反而看不清。
 */
interface Bubble extends StoredMessage {
  showTime: boolean
}

// ---------------------------------------------------------------------------
// 删除单条消息（本机副本）：右键消息 → 确认条 → 执行
// ---------------------------------------------------------------------------

/** 等待确认删除的消息；非空即显示确认条。 */
const pendingMessage = ref<StoredMessage | null>(null)
const deletingMessage = ref(false)
const deleteMessageError = ref<string | null>(null)

function askDeleteMessage(message: StoredMessage): void {
  pendingMessage.value = message
  deleteMessageError.value = null
}

function cancelDeleteMessage(): void {
  if (deletingMessage.value) return
  pendingMessage.value = null
  deleteMessageError.value = null
}

async function confirmDeleteMessage(): Promise<void> {
  const message = pendingMessage.value
  const peerId = chat.activeId
  if (!message || !peerId || deletingMessage.value) return

  deletingMessage.value = true
  deleteMessageError.value = null
  try {
    const reply = await chat.deleteMessage(peerId, message.msgId)
    if (reply.ok) {
      pendingMessage.value = null
    } else {
      deleteMessageError.value = reply.message ?? '删除失败'
    }
  } catch (err) {
    deleteMessageError.value = String(err)
  } finally {
    deletingMessage.value = false
  }
}

const bubbles = computed<Bubble[]>(() => {
  const items = chat.activeMessages
  const result: Bubble[] = []

  for (let i = 0; i < items.length; i += 1) {
    const current = items[i]
    const previous = items[i - 1]
    result.push({
      ...current,
      showTime: !previous || current.ts - previous.ts > 5 * 60 * 1000,
    })
  }

  return result
})

function formatTime(ts: number): string {
  const date = new Date(ts)
  const now = new Date()
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate()

  const hhmm = `${pad(date.getHours())}:${pad(date.getMinutes())}`
  if (sameDay) return hhmm

  return `${date.getMonth() + 1}/${date.getDate()} ${hhmm}`
}

function pad(value: number): string {
  return value.toString().padStart(2, '0')
}

/** 状态文案。`queued` 与 `failed` 说清「接下来会怎样」，而不只是报告一个状态。 */
function statusText(message: StoredMessage): string {
  switch (message.status) {
    case 'queued':
      return '等待对方上线'
    case 'failed':
      return '未送达'
    case 'sending':
      return '发送中'
    case 'read':
      return '已读'
    default:
      return ''
  }
}

// ---------------------------------------------------------------------------
// 已读回执（protocol §4.5）：会话可见时回 READ
// ---------------------------------------------------------------------------

/**
 * 已上报过的已读位置（peerId → msgId）。
 *
 * 只放内存：重复的 READ 对端是幂等的，丢了这层记忆只会多一帧；发失败时删掉，
 * 下次会话可见 / 来新消息再试。
 */
const readReported: Record<string, string> = {}

/**
 * 向对端回「已读」。
 *
 * 三个条件同时成立才发：当前打开的就是这个会话、组件还挂着（设置页 / 登录页会卸载它）、
 * 窗口确实可见（最小化时不能替用户假装看过）。取**最新一条**非闪照的对方消息发 READ，
 * 对端按「到这条为止」把更早的本端消息一起升级，不必逐条刷帧。
 */
async function reportRead(): Promise<void> {
  const peerId = chat.activeId
  if (!peerId || typeof document === 'undefined' || document.visibilityState !== 'visible') return

  const latest = [...chat.activeMessages]
    .reverse()
    .find((message) => message.direction === 'in' && !message.burnMeta)
  if (!latest) return
  if (readReported[peerId] === latest.msgId) return

  readReported[peerId] = latest.msgId
  const sent = await sendReadReceipt(peerId, latest.msgId)
  // 对端离线 / 连接刚断：不提示用户；清掉记忆等下次触发时再补。
  if (!sent) delete readReported[peerId]
}

function onVisibilityChange(): void {
  if (document.visibilityState === 'visible') void reportRead()
}

async function scrollToBottom(): Promise<void> {
  await nextTick()
  const el = scroller.value
  if (el) el.scrollTop = el.scrollHeight
}

/** 距底部是否够近（用户没在翻历史时，新消息才自动滚）。 */
function nearBottom(): boolean {
  const el = scroller.value
  if (!el) return true
  return el.scrollHeight - el.scrollTop - el.clientHeight < 120
}

function onInput(): void {
  notice.value = ''
  const el = inputEl.value
  if (!el) return

  // 自适应高度：先归零再按内容撑开，避免只增不减。
  el.style.height = 'auto'
  el.style.height = `${Math.min(el.scrollHeight, 132)}px`
}

function onCompositionStart(): void {
  composing.value = true
}

function onCompositionEnd(): void {
  composing.value = false
  onInput()
}

function onKeydown(event: KeyboardEvent): void {
  if (event.key !== 'Enter') return

  // 组词期间的 Enter 属于输入法，不是发送（中文用户的硬要求）。
  // 这条判断**与发送键设置无关**：切设置不能把 M3 验收过的行为弄丢。
  if (composing.value || event.isComposing) return

  if (settings.sendKey() === 'Ctrl+Enter') {
    // Ctrl/Cmd+Enter 发送；单独的 Enter 与 Shift+Enter 都交给输入框换行。
    if (event.ctrlKey || event.metaKey) {
      event.preventDefault()
      void submit()
    }
    return
  }

  // 默认档：Enter 发送，Ctrl/Cmd/Shift+Enter 换行，符合大多数 IM 的手感。
  if (event.ctrlKey || event.metaKey || event.shiftKey) return

  event.preventDefault()
  void submit()
}

async function submit(): Promise<void> {
  const peerId = chat.activeId
  if (!peerId || !canSend.value) return

  const content = draft.value
  draft.value = ''
  notice.value = ''
  // 消息已发出：立刻补一个 isTyping:false，别让对方盯着"正在输入"等一条已经到了的话
  chat.stopTyping(peerId)

  const el = inputEl.value
  if (el) el.style.height = 'auto'

  await scrollToBottom()
  const wasBurn = burnMode.value
  const result = await chat.send(peerId, content, wasBurn)

  // 发出去就关掉开关：下一条默认是普通消息。
  // 闪照那条失败时也关——它已经不在队列里（闪照不允许离线），重试没有意义。
  if (wasBurn) burnMode.value = false

  if (!result.ok && result.message) {
    // 失败不吞：把后端给的原因写在输入区上方，同时气泡本身也会变「未送达」。
    notice.value = result.message
  }

  await scrollToBottom()
}

/**
 * 选文件并发送（FR-FL1）。
 *
 * 走系统对话框（原生外观，PRD 的"桌面软件"底线）；超过 200 MB 在 Rust 侧就拒，
 * 提示写在输入区上方，与文本失败同一处，不打断当前会话。
 */
async function pickAndSendFile(): Promise<void> {
  const peerId = chat.activeId
  if (!peerId) return

  const path = await pickFile()
  if (!path) return // 用户取消选择，不算错误

  // 闪照只对图片有意义（FR-B5）：普通文件没有"看一眼就烧"的语义，
  // 硬当闪照发会让接收方拿到一份打不开的加密二进制。
  // 这里不静默降级，而是在提示里说清"已按普通文件发送"。
  const asBurn = burnMode.value && isImagePath(path)
  if (burnMode.value && !asBurn) {
    notice.value = '闪照只能发图片，已按普通文件发送'
  }

  await scrollToBottom()
  const result = await sendFile(peerId, path, asBurn)

  if (!result.ok && result.message) {
    notice.value = result.message
  } else if (result.ok) {
    // 本地立刻上屏卡片：fileId/msgId 从受理结果来，
    // 后续进度由 file:progress / file:state 事件驱动（stores/file.ts）。
    chat.appendLocalFile(peerId, {
      msgId: result.msgId!,
      ts: Date.now(),
      name: pathNameOf(path),
      size: result.total ?? 0,
      fileId: result.fileId!,
      msgType: result.msgType ?? 'file',
      burn: asBurn,
    })
    if (asBurn) burnMode.value = false
  }

  await scrollToBottom()
}

/** 按扩展名判断是否图片（与 Rust 侧 `is_image_name` 同一口径）。 */
function isImagePath(path: string): boolean {
  return /\.(png|jpe?g|gif|webp)$/i.test(path)
}

/** 从完整路径取文件名（显示用；Rust 侧另有净化）。 */
function pathNameOf(path: string): string {
  return path.split(/[\\/]/).pop() ?? path
}

async function retry(message: StoredMessage): Promise<void> {
  await chat.resend(message)
}

function onLoadMore(): void {
  if (chat.activeId) void chat.loadMore(chat.activeId)
}

// 切换会话：滚到底，并把焦点放回输入框（连着聊几条时不用每次点一下）。
watch(
  () => chat.activeId,
  (id, previous) => {
    // 切会话前把正在揭开的闪照烧掉：明文留在内存里而界面上已经"看过了"，
    // 是最容易漏的一条（FR-B4）。
    void burn.stop()
    burnMode.value = false

    // 上一段会话的输入状态也要收尾：不补这个 false，对方会一直看到"正在输入"
    // 直到 3 秒兜底过期；而人已经跑去跟别人聊了，那份兜底看着像卡住。
    if (previous) chat.stopTyping(previous)

    if (!id) return
    void scrollToBottom()
    void nextTick(() => inputEl.value?.focus())
  },
)

/**
 * 敲一下就告诉对端（有节流，见 chat.pingTyping）。
 *
 * 放在 `watch` 而不是模板的 `@input` 上：输入法组词期间 `v-model` 也会变，
 * 但那时用户还没"打完"，提示对方正在输入恰好是对的——真正要挡的是
 * Enter 提交，那条已经由 `composing` 拦住了。
 */
watch(draft, (value) => {
  const peerId = chat.activeId
  if (!peerId) return
  chat.pingTyping(peerId, value.trim().length > 0)
})

onMounted(() => {
  document.addEventListener('visibilitychange', onVisibilityChange)
  void reportRead()
})

onUnmounted(() => {
  // 关窗口 / 路由离开：同样要烧掉。
  document.removeEventListener('visibilitychange', onVisibilityChange)
  void burn.stop()
  // 也别忘了告诉对方"我不打字了"，否则对面要等 3 秒兜底才消掉。
  if (chat.activeId) chat.stopTyping(chat.activeId)
})

// 会话切换、历史载入、对方新消息到达：任一变化都重新评估要不要回一条 READ。
watch(
  () => [chat.activeId, chat.activeMessages.length] as const,
  () => void reportRead(),
)

// 新消息：只有本来就在底部时才跟着滚，否则会把正在翻历史的用户拽回去。
watch(
  () => chat.activeMessages.length,
  () => {
    if (nearBottom()) void scrollToBottom()
  },
)
</script>

<template>
  <section class="chat" :class="{ blank: !peer }">
    <template v-if="peer">
      <header class="head">
        <span class="head-avatar" aria-hidden="true">
          <AvatarBadge :avatar="peer.avatar" :name="peer.nickname" :size="32" />
        </span>
        <span class="head-meta">
          <span class="head-name">{{ peer.nickname }}</span>
          <!-- 正在输入时替换掉在线状态：两行都显示会让标题区在打字时上下跳 -->
          <TypingIndicator v-if="peerTyping" :name="peer.nickname" />
          <span v-else class="head-state" :class="{ on: peer.online }">
            {{ peer.online ? '在线' : '离线 · 消息会排队，上线后送达' }}
          </span>
        </span>
      </header>

      <div ref="scroller" class="thread">
        <button
          v-if="chat.hasMore[peer.userId]"
          class="more"
          type="button"
          :disabled="chat.loadingHistory"
          @click="onLoadMore"
        >
          {{ chat.loadingHistory ? '加载中…' : '加载更早的消息' }}
        </button>

        <div v-if="bubbles.length === 0" class="thread-empty">
          <p>还没有消息</p>
          <p class="thread-empty-hint">消息在两端直连传输，不经过服务端</p>
        </div>

        <template v-for="message in bubbles" :key="message.msgId">
          <p v-if="message.showTime" class="stamp">{{ formatTime(message.ts) }}</p>

          <div
            class="line"
            :class="message.direction === 'out' ? 'out' : 'in'"
            @contextmenu.prevent="askDeleteMessage(message)"
          >
            <!-- 对方头像贴在气泡左侧（与微信 / QQ 一致）：每条都显示，
                 连续发言也不合并——头像位置本身就是"谁在说"的定位锚点。 -->
            <span v-if="message.direction === 'in'" class="line-avatar" aria-hidden="true">
              <AvatarBadge :avatar="peer.avatar" :name="peer.nickname" :size="32" />
            </span>

            <!-- 闪照 → 四态气泡；文件/图片 → 卡片；其余 → 文本气泡。 -->
            <div v-if="message.burnMeta" class="bubble file-bubble">
              <BurnBubble :message="message" />
            </div>
            <div
              v-else-if="message.msgType === 'file' || message.msgType === 'image'"
              class="bubble file-bubble"
            >
              <FileCard :message="message" />
            </div>
            <div v-else class="bubble" :class="{ failed: message.status === 'failed' }">
              {{ message.content }}
            </div>

            <span v-if="message.direction === 'out'" class="state">
              <svg
                v-if="message.status === 'sending'"
                class="spin"
                viewBox="0 0 16 16"
                width="12"
                height="12"
                aria-hidden="true"
              >
                <circle
                  cx="8"
                  cy="8"
                  r="5.6"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.6"
                  stroke-dasharray="10 26"
                  stroke-linecap="round"
                />
              </svg>

              <svg
                v-else-if="message.status === 'delivered'"
                viewBox="0 0 16 16"
                width="12"
                height="12"
                aria-hidden="true"
              >
                <path
                  d="M3.4 8.4 6.4 11.4 12.6 5"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.7"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>

              <!-- 已读用双勾 + 「已读」文案：与「已送达」的单勾一眼可分 -->
              <svg
                v-else-if="message.status === 'read'"
                class="read-mark"
                viewBox="0 0 16 16"
                width="14"
                height="12"
                aria-hidden="true"
              >
                <path
                  d="M2.2 8.6 4.8 11.2 9.2 5.8"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.7"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
                <path
                  d="M6.4 8.6 9 11.2 13.8 5.8"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.7"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>

              <button
                v-if="
                  message.status === 'failed' &&
                  !message.burnMeta &&
                  message.msgType !== 'file' &&
                  message.msgType !== 'image'
                "
                class="retry"
                type="button"
                title="重新发送"
                @click="retry(message)"
              >
                重发
              </button>

              <span v-if="statusText(message)" class="state-text">{{ statusText(message) }}</span>
            </span>

            <!-- 自己的头像固定在右侧：放在状态标记之后，与对方头像左右镜像。 -->
            <span v-if="message.direction === 'out'" class="line-avatar" aria-hidden="true">
              <AvatarBadge :avatar="auth.avatar" :name="auth.nickname ?? '我'" :size="32" />
            </span>
          </div>
        </template>
      </div>

      <div v-if="pendingMessage" class="confirm" role="alertdialog" aria-label="确认删除消息">
        <p class="confirm-title">删除这条消息？</p>
        <p class="confirm-note">只删本机这一份，对方设备上的记录仍然保留。</p>
        <div class="confirm-actions">
          <button class="danger" type="button" :disabled="deletingMessage" @click="confirmDeleteMessage">
            {{ deletingMessage ? '删除中…' : '删除' }}
          </button>
          <button type="button" :disabled="deletingMessage" @click="cancelDeleteMessage">取消</button>
        </div>
        <p v-if="deleteMessageError" class="confirm-error">{{ deleteMessageError }}</p>
      </div>

      <footer class="composer">
        <p v-if="notice" class="notice">{{ notice }}</p>
        <!-- 焚毁没能清干净磁盘密文：如实提示，不假装成功（protocol §8.4） -->
        <p v-if="burn.warning" class="notice warn">{{ burn.warning }}</p>

        <div class="input-wrap" :class="{ burning: burnMode }">
          <button
            class="attach"
            type="button"
            title="发送文件"
            :disabled="!chat.activeId"
            @click="pickAndSendFile"
          >
            <svg viewBox="0 0 20 20" width="16" height="16" aria-hidden="true">
              <path
                d="M13.5 6.5 8 12a2.1 2.1 0 0 0 3 3l5.2-5.2a3.6 3.6 0 0 0-5.1-5.1L5.6 10.2a5.1 5.1 0 0 0 7.2 7.2l4.7-4.7"
                fill="none"
                stroke="currentColor"
                stroke-width="1.5"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </button>

          <button
            class="burn-toggle"
            type="button"
            :class="{ on: burnMode }"
            :disabled="!peer.online"
            :title="
              peer.online
                ? burnMode
                  ? '下一条发闪照（已开启）'
                  : '下一条发闪照'
                : '闪照需要对方在线'
            "
            :aria-pressed="burnMode"
            @click="burnMode = !burnMode"
          >
            <svg viewBox="0 0 20 20" width="16" height="16" aria-hidden="true">
              <path
                d="M10 2.6c.4 2.6-1.5 3.6-2.4 4.9-1 1.4-1.2 2.6-.6 3.9.4-1 1-1.6 1.8-2 .2 1.9 1.3 2.4 1.6 3.9 1.7-.9 2.4-2.5 2-4.3 1.9 1.3 2.9 2.9 2.4 4.7-.5 2.2-2.6 3.6-4.9 3.6-3 0-5.1-1.9-5.1-4.7 0-4 3.4-6 5.2-10Z"
                fill="none"
                stroke="currentColor"
                stroke-width="1.3"
                stroke-linejoin="round"
              />
            </svg>
            <span v-if="burnMode" class="burn-badge">闪照</span>
          </button>

          <textarea
            ref="inputEl"
            v-model="draft"
            class="input"
            rows="1"
            :placeholder="placeholder"
            :maxlength="MAX_CHARS + 200"
            @input="onInput"
            @keydown="onKeydown"
            @compositionstart="onCompositionStart"
            @compositionend="onCompositionEnd"
          />

          <button class="send" type="button" :disabled="!canSend" title="发送" @click="submit">
            <svg viewBox="0 0 20 20" width="18" height="18" aria-hidden="true">
              <path
                d="M3 10 17 3.6 12.8 17l-2.6-5.2L3 10Z"
                fill="none"
                stroke="currentColor"
                stroke-width="1.5"
                stroke-linejoin="round"
              />
            </svg>
          </button>
        </div>

        <p class="counter" :class="{ over: tooLong }">
          <template v-if="tooLong">已超出 {{ draftLength - MAX_CHARS }} 字，无法发送</template>
          <template v-else-if="draftLength > MAX_CHARS - 200">{{ draftLength }} / {{ MAX_CHARS }}</template>
        </p>
      </footer>
    </template>

    <EmptyState
      v-else
      tone="stage"
      title="还没有打开的会话"
      hint="登录并添加好友后，选择左侧会话开始聊天。消息与文件在两端之间直连传输，服务端只负责账号与端点发现。"
    >
      <template #art>
        <svg viewBox="0 0 240 120" width="240" height="120">
          <rect
            x="12"
            y="38"
            width="52"
            height="44"
            rx="12"
            fill="none"
            stroke="currentColor"
            stroke-width="1.4"
          />
          <rect
            x="176"
            y="38"
            width="52"
            height="44"
            rx="12"
            fill="none"
            stroke="currentColor"
            stroke-width="1.4"
          />

          <path
            d="M70 60h100"
            stroke="currentColor"
            stroke-width="1.4"
            stroke-dasharray="5 5"
            opacity="0.8"
          />
          <circle cx="70" cy="60" r="2.6" fill="currentColor" />
          <circle cx="170" cy="60" r="2.6" fill="currentColor" />

          <path d="M24 54h22M24 64h14" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" opacity="0.55" />
          <path d="M188 54h22M188 64h14" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" opacity="0.55" />
        </svg>
      </template>
    </EmptyState>
  </section>
</template>

<style scoped>
.chat {
  display: flex;
  flex-direction: column;
  min-height: 0;
  min-width: 0;
  /* 聊天区背景由设置驱动（T4.5）：变量在 tokens.css 里按 `data-wallpaper` 切换，
     组件不再写死渐变与网格 —— 写死的话"换背景"就得改这里。 */
  background-color: var(--chat-bg);
  background-image: var(--chat-bg-image);
  background-size: var(--chat-bg-size);
}

/* 空状态居中。用类而不是 `:has(.head)`：后者依赖较新的选择器，
   而这里只是换个主轴对齐，没必要为它承担解析失败就整块塌掉的风险。 */
.chat.blank {
  align-items: center;
  justify-content: center;
}

/* ---------- 会话头部 ---------- */

.head {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  flex: none;
  height: 56px;
  padding: 0 var(--sp-5);
  border-bottom: 1px solid var(--border);
  background: var(--glass);
  backdrop-filter: blur(8px);
}

/* 头像统一由 AvatarBadge 渲染；这层只保留尺寸 */
.head-avatar {
  display: block;
  width: 32px;
  height: 32px;
  flex: none;
}

.head-meta {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
}

.head-name {
  font-size: var(--fs-md);
  font-weight: 600;
  color: var(--text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.head-state {
  font-size: var(--fs-xs);
  color: var(--text-faint);
}

.head-state.on {
  color: var(--ok);
}

/* ---------- 消息流 ---------- */

.thread {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: var(--sp-4) var(--sp-5) var(--sp-2);
  scroll-behavior: smooth;
}

.more {
  display: block;
  margin: 0 auto var(--sp-3);
  padding: 0 var(--sp-3);
  height: 26px;
  border-radius: var(--r-full);
  border: 1px solid var(--border);
  background: var(--panel);
  color: var(--text-dim);
  font-size: var(--fs-xs);
  transition:
    background var(--dur-fast) var(--ease),
    color var(--dur-fast) var(--ease);
}

.more:hover:not(:disabled) {
  background: var(--panel-hover);
  color: var(--text);
}

.thread-empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: var(--sp-1);
  height: 100%;
  color: var(--text-faint);
  font-size: var(--fs-sm);
}

.thread-empty-hint {
  font-size: var(--fs-xs);
}

.stamp {
  margin: var(--sp-3) auto var(--sp-2);
  text-align: center;
  font-size: var(--fs-xs);
  color: var(--text-faint);
  font-variant-numeric: tabular-nums;
}

.line {
  display: flex;
  align-items: flex-end;
  gap: var(--sp-2);
  margin-bottom: var(--sp-2);
  max-width: 100%;
}

.line.in {
  justify-content: flex-start;
}

.line.out {
  justify-content: flex-end;
}

/* 气泡旁的头像：每条消息都有（对方在左、自己在右），与头部同尺寸 32。
   `.line` 默认 `align-items: flex-end` 是为了让状态文案贴着气泡底边；
   头像要贴气泡顶边（多行消息时头像不跟着往下掉），所以单独 `flex-start`。 */
.line-avatar {
  display: block;
  flex: none;
  align-self: flex-start;
}

.bubble {
  max-width: min(560px, 68%);
  padding: var(--sp-2) var(--sp-3);
  border-radius: var(--r-lg);
  font-size: var(--fs-md);
  line-height: 1.65;
  /* 消息里的换行与连续空格必须保留：聊天里「看起来一样但排版不同」是缺陷 */
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

.line.in .bubble {
  background: var(--panel);
  color: var(--text);
  border: 1px solid var(--border);
  border-bottom-left-radius: var(--r-sm);
}

.line.out .bubble {
  background: var(--accent);
  color: var(--on-accent);
  border-bottom-right-radius: var(--r-sm);
}

/* 文件 / 图片卡片：卡片自带面板底色，气泡壳只留圆角与对齐，
   不再叠一层方向色——蓝色底上再放蓝色边框卡片没法看。 */
.bubble.file-bubble {
  padding: 0;
  background: transparent;
  border: none;
}

.line.in .bubble.file-bubble {
  background: transparent;
  border: none;
  border-bottom-left-radius: var(--r-sm);
}

.line.out .bubble.file-bubble {
  background: transparent;
  color: var(--text);
  border: none;
  border-bottom-right-radius: var(--r-sm);
}

/* 文件气泡的辅助按钮（重发不会出现，但保留状态标记的底色可读性） */
.line.out .bubble.file-bubble + .state {
  color: var(--text-dim);
}

.line.out .bubble.failed {
  background: var(--danger-soft);
  color: var(--text);
  border: 1px solid var(--danger);
}

.state {
  display: flex;
  align-items: center;
  gap: var(--sp-1);
  flex: none;
  padding-bottom: 2px;
  font-size: var(--fs-xs);
  color: var(--text-faint);
}

.state-text {
  white-space: nowrap;
}

.read-mark {
  color: var(--accent);
}

.spin {
  animation: spin 900ms linear infinite;
  color: var(--text-faint);
}

@keyframes spin {
  to {
    transform: rotate(360deg);
  }
}

.retry {
  padding: 0 6px;
  height: 18px;
  border-radius: var(--r-full);
  border: 1px solid var(--danger);
  color: var(--danger);
  font-size: var(--fs-xs);
  transition: background var(--dur-fast) var(--ease);
}

.retry:hover {
  background: var(--danger-soft);
}

/* ---------- 输入区 ---------- */

.composer {
  flex: none;
  padding: var(--sp-2) var(--sp-5) var(--sp-3);
  border-top: 1px solid var(--border);
  background: var(--bg-elevated);
}

.notice {
  margin-bottom: var(--sp-2);
  padding: var(--sp-1) var(--sp-3);
  border-radius: var(--r-sm);
  background: var(--danger-soft);
  color: var(--danger);
  font-size: var(--fs-xs);
  line-height: 1.6;
}

/* 焚毁未清干净的提示用 warn 色：它不是"发送失败"，而是"删了但没删透" */
.notice.warn {
  background: var(--accent-soft);
  color: var(--warn);
}

.input-wrap {
  display: flex;
  align-items: flex-end;
  gap: var(--sp-2);
  padding: var(--sp-2);
  border-radius: var(--r-md);
  background: var(--panel);
  border: 1px solid var(--border);
  transition: border-color var(--dur-fast) var(--ease);
}

.input-wrap:focus-within {
  border-color: var(--border-strong);
}

/* 闪照模式：整条输入区变主色边框，用户不必回头看角标也知道下一条会焚 */
.input-wrap.burning {
  border-color: var(--warn);
  background: var(--panel-hover);
}

.burn-toggle {
  position: relative;
  display: grid;
  place-items: center;
  width: 28px;
  height: 28px;
  flex: none;
  border-radius: var(--r-sm);
  color: var(--text-faint);
  transition:
    color var(--dur-fast) var(--ease),
    background var(--dur-fast) var(--ease);
}

.burn-toggle:hover:not(:disabled) {
  color: var(--warn);
  background: var(--panel-hover);
}

.burn-toggle.on {
  color: var(--warn);
  background: var(--accent-soft);
}

/* 开着的角标：图标右上角一个极小圆点，避免和"发送"按钮抢视觉 */
.burn-badge {
  position: absolute;
  right: -14px;
  top: -6px;
  padding: 0 4px;
  height: 14px;
  display: grid;
  place-items: center;
  border-radius: var(--r-full);
  background: var(--warn);
  color: var(--on-accent);
  font-size: 9px;
  font-weight: 600;
  line-height: 1;
}

.input {
  flex: 1;
  min-height: 22px;
  max-height: 132px;
  padding: 0 var(--sp-1);
  background: none;
  border: none;
  resize: none;
  font-family: inherit;
  font-size: var(--fs-md);
  line-height: 1.65;
  color: var(--text);
  overflow-y: auto;
}

.input::placeholder {
  color: var(--text-faint);
}

.send {
  display: grid;
  place-items: center;
  width: 30px;
  height: 30px;
  flex: none;
  border-radius: var(--r-sm);
  color: var(--text-faint);
  transition:
    background var(--dur-fast) var(--ease),
    color var(--dur-fast) var(--ease);
}

.send:not(:disabled) {
  background: var(--accent);
  color: var(--on-accent);
}

.send:not(:disabled):hover {
  background: var(--accent-hover);
}

.counter {
  min-height: 16px;
  margin-top: var(--sp-1);
  text-align: right;
  font-size: var(--fs-xs);
  color: var(--text-faint);
  font-variant-numeric: tabular-nums;
}

.counter.over {
  color: var(--danger);
}

/* ---------- 删除确认条（与会话列表同一套语言） ---------- */
.confirm {
  margin: 0 var(--sp-4) var(--sp-2);
  padding: var(--sp-3);
  border-radius: var(--r-sm);
  border: 1px solid var(--danger);
  background: var(--danger-soft);
}

.confirm-title {
  margin: 0;
  font-size: var(--fs-sm);
  line-height: 1.45;
  color: var(--text);
}

.confirm-note {
  margin: var(--sp-1) 0 0;
  font-size: var(--fs-xs);
  line-height: 1.5;
  color: var(--text-faint);
}

.confirm-actions {
  display: flex;
  gap: var(--sp-2);
  margin-top: var(--sp-2);
}

.confirm-actions button {
  padding: 4px 12px;
  border: 1px solid transparent;
  border-radius: var(--r-sm);
  background: var(--bg-elevated);
  color: var(--text);
  font-size: var(--fs-xs);
  cursor: pointer;
}

.confirm-actions button.danger {
  background: var(--danger);
  color: var(--on-accent);
}

.confirm-actions button.danger:hover:not(:disabled) {
  background: var(--danger-active);
}

.confirm-actions button:disabled {
  opacity: 0.6;
  cursor: default;
}

.confirm-error {
  margin: var(--sp-1) 0 0;
  color: var(--danger);
  font-size: var(--fs-xs);
}
</style>
