<script setup lang="ts">
/**
 * 会话列表栏。
 *
 * 只读 chat store 的派生数据，昵称/头像/在线状态从 friend store 补齐——
 * 本地库只存 `peerId`（会话主体是「人」，不是「关系」的快照），
 * 昵称改了要立刻跟着变，把昵称冗余进消息记录会让改名后历史里出现两个名字。
 *
 * 红点语义与联系人栏不同：这里表示**未读消息**，那里表示**待处理申请**。
 * 视觉刻意一致（同一套角标），因为对用户来说是同一种「有事找你」。
 */
import { computed, ref } from 'vue'
import { useChatStore } from '../stores/chat'
import { useFriendStore } from '../stores/friend'
import AvatarBadge from './AvatarBadge.vue'
import EmptyState from './EmptyState.vue'

const emit = defineEmits<{ compose: [] }>()

const chat = useChatStore()
const friend = useFriendStore()

/** 搜索框内容：前端过滤，不打网络请求（会话数量级很小，本地过滤够用）。 */
const keyword = ref('')

/** 会话 + 对方资料拼成一行。 */
interface Row {
  peerId: string
  nickname: string
  avatar?: string
  online: boolean
  preview: string
  lastMsgAt: number
  unread: number
}

// ---------------------------------------------------------------------------
// 删除会话（本机副本）：右键会话 → 底部确认条 → 执行
// ---------------------------------------------------------------------------

/** 等待确认删除的会话；非空即显示确认条。 */
const pendingPeer = ref<string | null>(null)
const deleting = ref(false)
const deleteError = ref<string | null>(null)

const pendingName = computed(
  () => rows.value.find((row) => row.peerId === pendingPeer.value)?.nickname ?? '这个会话',
)

function askDelete(peerId: string): void {
  pendingPeer.value = peerId
  deleteError.value = null
}

function cancelDelete(): void {
  if (deleting.value) return
  pendingPeer.value = null
  deleteError.value = null
}

async function confirmDelete(): Promise<void> {
  const peerId = pendingPeer.value
  if (!peerId || deleting.value) return

  deleting.value = true
  deleteError.value = null
  try {
    const reply = await chat.deleteConversation(peerId)
    if (reply.ok) {
      pendingPeer.value = null
    } else {
      deleteError.value = reply.message ?? '删除失败'
    }
  } catch (err) {
    deleteError.value = String(err)
  } finally {
    deleting.value = false
  }
}

const rows = computed<Row[]>(() => {
  const byId = new Map(friend.friends.map((item) => [item.userId, item]))
  const query = keyword.value.trim().toLowerCase()

  return chat.listSorted
    .map((item) => {
      const profile = byId.get(item.peerId)
      return {
        peerId: item.peerId,
        // 非好友（例如关系被解除、或对方注销）拿不到资料：
        // 显示 userId 而不是「未知用户」——后者会让人以为是自己这边出了问题。
        nickname: profile?.nickname ?? item.peerId,
        avatar: profile?.avatar,
        online: profile?.online ?? false,
        preview: item.lastPreview,
        lastMsgAt: item.lastMsgAt,
        unread: item.unread,
      }
    })
    .filter((row) => query.length === 0 || row.nickname.toLowerCase().includes(query))
})

/**
 * 时间格式：今天只显示时分，昨天写「昨天」，今年写月/日，跨年带年份。
 *
 * 不引日期库：只有这一个地方用，四个分支就够了，
 * 而多一个依赖会让打包体积和 CI 时间都涨。
 */
function formatTime(ts: number): string {
  if (!ts) return ''

  const date = new Date(ts)
  const now = new Date()
  const startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime()

  if (ts >= startOfToday) {
    return `${pad(date.getHours())}:${pad(date.getMinutes())}`
  }

  if (ts >= startOfToday - 86_400_000) {
    return '昨天'
  }

  if (date.getFullYear() === now.getFullYear()) {
    return `${date.getMonth() + 1}/${date.getDate()}`
  }

  return `${date.getFullYear()}/${date.getMonth() + 1}/${date.getDate()}`
}

function pad(value: number): string {
  return value.toString().padStart(2, '0')
}
</script>

<template>
  <aside class="sessions">
    <div class="head">
      <h2>消息</h2>
      <button
        class="compose"
        type="button"
        aria-label="发起会话"
        title="发起会话（从联系人里选）"
        @click="emit('compose')"
      >
        <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true">
          <path d="M8 3.5v9M3.5 8h9" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
        </svg>
      </button>
    </div>

    <label class="search">
      <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
        <circle cx="7" cy="7" r="4.2" fill="none" stroke="currentColor" stroke-width="1.3" />
        <path d="M10.2 10.2 13.4 13.4" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
      </svg>
      <input v-model="keyword" type="text" placeholder="搜索会话" />
    </label>

    <div v-if="rows.length > 0" class="list" role="list">
      <button
        v-for="row in rows"
        :key="row.peerId"
        class="row"
        :class="{ active: chat.activeId === row.peerId }"
        type="button"
        role="listitem"
        :data-peer="row.peerId"
        @click="chat.open(row.peerId)"
        @contextmenu.prevent="askDelete(row.peerId)"
      >
        <span class="avatar" aria-hidden="true">
          <AvatarBadge :avatar="row.avatar" :name="row.nickname" :size="36" />
          <span v-if="row.online" class="dot" />
        </span>

        <span class="meta">
          <span class="line">
            <span class="name">{{ row.nickname }}</span>
            <span class="time">{{ formatTime(row.lastMsgAt) }}</span>
          </span>
          <span class="line">
            <span class="preview">{{ row.preview }}</span>
            <span v-if="row.unread > 0" class="badge">{{ row.unread > 99 ? '99+' : row.unread }}</span>
          </span>
        </span>
      </button>

      <p v-if="chat.queued > 0" class="queue-hint">
        {{ chat.queued }} 条消息等待对方上线后送达
      </p>
    </div>

    <EmptyState v-else-if="keyword.trim().length > 0" title="没有匹配的会话" hint="换个关键词试试" />

    <!-- 本地库没连上时列表本来就是空的。不说清楚原因，这页和"记录被删光了"
         长得一模一样——这是用户最难自行判断的一种"看起来坏了"。 -->
    <EmptyState
      v-else-if="chat.listError === 'storage_unavailable' || chat.listError === 'storage_error'"
      title="历史暂不可用"
      hint="本地数据库没连上，恢复后会自动回来（不用重新登录）"
    />

    <EmptyState
      v-else
      title="还没有会话"
      hint="去联系人里选一位好友开始聊天"
      action="选择好友"
      @action="emit('compose')"
    >
      <template #art>
        <svg viewBox="0 0 64 64" width="64" height="64">
          <rect
            x="9.5"
            y="14.5"
            width="45"
            height="29"
            rx="8"
            fill="none"
            stroke="currentColor"
            stroke-width="1.4"
            stroke-dasharray="4 4"
          />
          <path
            d="M24 31h16M24 25h10"
            stroke="currentColor"
            stroke-width="1.6"
            stroke-linecap="round"
            opacity="0.7"
          />
          <circle cx="43" cy="25" r="2" fill="currentColor" opacity="0.5" />
        </svg>
      </template>
    </EmptyState>
    <div v-if="pendingPeer" class="confirm" role="alertdialog" aria-label="确认删除会话">
      <p class="confirm-title">删除与「{{ pendingName }}」的聊天记录？</p>
      <p class="confirm-note">只删本机这一份，对方设备上的记录仍然保留。</p>
      <div class="confirm-actions">
        <button class="danger" type="button" :disabled="deleting" @click="confirmDelete">
          {{ deleting ? '删除中…' : '删除' }}
        </button>
        <button type="button" :disabled="deleting" @click="cancelDelete">取消</button>
      </div>
      <p v-if="deleteError" class="confirm-error">{{ deleteError }}</p>
    </div>

  </aside>
</template>

<style scoped>
.sessions {
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: var(--panel);
  border-right: 1px solid var(--border);
}

.head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: var(--sp-4) var(--sp-4) var(--sp-2);
}

.head h2 {
  font-size: var(--fs-lg);
  font-weight: 600;
}

.compose {
  display: grid;
  place-items: center;
  width: 28px;
  height: 28px;
  border-radius: var(--r-sm);
  color: var(--text-dim);
  border: 1px solid var(--border);
  transition:
    background var(--dur-fast) var(--ease),
    color var(--dur-fast) var(--ease);
}

.compose:hover {
  background: var(--panel-hover);
  color: var(--text);
}

.search {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  margin: 0 var(--sp-3) var(--sp-2);
  padding: 0 var(--sp-3);
  height: 32px;
  flex: none;
  border-radius: var(--r-sm);
  background: var(--bg-elevated);
  border: 1px solid var(--border);
  color: var(--text-faint);
}

.search input {
  width: 100%;
  background: none;
  border: none;
  font-size: var(--fs-sm);
  color: var(--text);
}

.search input::placeholder {
  color: var(--text-faint);
}

.search:focus-within {
  border-color: var(--border-strong);
}

.list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 0 var(--sp-2) var(--sp-3);
}

.row {
  position: relative;
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  width: 100%;
  padding: var(--sp-2);
  border-radius: var(--r-md);
  text-align: left;
  transition: background var(--dur-fast) var(--ease);
}

.row:hover {
  background: var(--panel-hover);
}

.row.active {
  background: var(--panel-active);
}

/* 选中态左侧竖条：只靠背景色区分时，深色主题下很难一眼看出选中了哪一条 */
.row.active::before {
  content: '';
  position: absolute;
  left: 0;
  width: 2px;
  height: 26px;
  border-radius: var(--r-full);
  background: var(--accent);
}

/* 头像是统一组件，这层只保留定位（在线点挂在它右下角）与尺寸 */
.avatar {
  position: relative;
  display: block;
  width: 36px;
  height: 36px;
  flex: none;
}

/* 在线点压在头像右下角，不额外占一行——列表行高要稳定 */
.avatar .dot {
  position: absolute;
  right: -2px;
  bottom: -2px;
  width: 9px;
  height: 9px;
  border-radius: var(--r-full);
  background: var(--ok);
  border: 2px solid var(--panel);
}

.meta {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
  flex: 1;
}

.line {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  min-width: 0;
}

.name {
  flex: 1;
  font-size: var(--fs-md);
  color: var(--text);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.time {
  flex: none;
  font-size: var(--fs-xs);
  color: var(--text-faint);
  font-variant-numeric: tabular-nums;
}

.preview {
  flex: 1;
  font-size: var(--fs-sm);
  color: var(--text-dim);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.badge {
  flex: none;
  min-width: 16px;
  height: 16px;
  padding: 0 5px;
  border-radius: var(--r-full);
  background: var(--danger);
  color: var(--on-accent);
  font-size: var(--fs-xs);
  line-height: 16px;
  text-align: center;
  font-variant-numeric: tabular-nums;
}

.queue-hint {
  margin-top: var(--sp-2);
  padding: var(--sp-2) var(--sp-3);
  border-radius: var(--r-sm);
  background: var(--bg-elevated);
  color: var(--text-faint);
  font-size: var(--fs-xs);
  line-height: 1.5;
}

/* ---------- 删除确认条 ----------
   刻意做成列表底部的一条，而不是模态弹窗：删除只需要一次确认，
   弹窗会把整个界面挡住，反而像是"出了大事"。 */
.confirm {
  margin-top: var(--sp-2);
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
