<script setup lang="ts">
/**
 * 联系人视图（中间栏，导航「联系人」态）。
 *
 * 三个面板共用同一栏宽，靠 `panel` 本地切换，不引入路由：
 * 「好友列表 ⇄ 新的朋友」是软导航，不存在前进/后退语义。
 * 好友行整行置灰表达离线（FR-F4 离线置灰），在线状态点是辅助信息。
 *
 * 依赖 store：friend（列表 / 待处理 / 同意 / 拒绝动作）。
 */
import { computed, ref } from 'vue'
import { useFriendStore } from '../stores/friend'
import AddFriendDialog from './AddFriendDialog.vue'
import AvatarBadge from './AvatarBadge.vue'
import EmptyState from './EmptyState.vue'

/**
 * 点好友开聊。向上抛而不是在这里直接调 chat store：
 * 「切到消息栏」是 App 的布局决定，组件只表达「想跟这个人聊」。
 * 不抛事件的话，组件得知道 NavRail 的存在，导航结构一改就要跟着改。
 */
const emit = defineEmits<{ chat: [userId: string] }>()

const friend = useFriendStore()

type Panel = 'friends' | 'requests'
const panel = ref<Panel>('friends')
const showAdd = ref(false)

/** 正在处理中的申请（同意/拒绝期间按钮转圈禁用，防双击重复提交）。 */
const busy = ref(new Set<string>())
/** 同意/拒绝失败的行内提示（如存储不可用 1008 或连接重连中），不能静默吞掉。 */
const pendingError = ref<string | null>(null)

const requestsSorted = computed(() =>
  [...friend.pending].sort((a, b) => b.ts - a.ts),
)

async function handle(fromUserId: string, action: 'accept' | 'reject'): Promise<void> {
  if (busy.value.has(fromUserId)) return
  busy.value.add(fromUserId)
  pendingError.value = null
  try {
    const reply =
      action === 'accept'
        ? await friend.acceptPending(fromUserId)
        : await friend.rejectPending(fromUserId)
    if (!reply.ok) {
      pendingError.value = reply.message ?? '操作失败，请稍后重试'
    }
  } catch (err) {
    pendingError.value = err instanceof Error ? err.message : String(err || '操作失败，请稍后重试')
  } finally {
    busy.value.delete(fromUserId)
  }
}

function timeLabel(ts: number): string {
  const date = new Date(ts * 1000)
  const now = new Date()
  const sameDay = date.toDateString() === now.toDateString()
  const hhmm = `${String(date.getHours()).padStart(2, '0')}:${String(date.getMinutes()).padStart(2, '0')}`
  return sameDay ? hhmm : `${date.getMonth() + 1}月${date.getDate()}日`
}
</script>

<template>
  <aside class="contacts">
    <div class="head">
      <button
        v-if="panel === 'requests'"
        class="back"
        type="button"
        aria-label="返回联系人列表"
        @click="panel = 'friends'"
      >
        <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
          <path
            d="M10 3.5 5.5 8l4.5 4.5"
            fill="none"
            stroke="currentColor"
            stroke-width="1.4"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
      </button>
      <h2>{{ panel === 'friends' ? '联系人' : '新的朋友' }}</h2>
      <button
        v-if="panel === 'friends'"
        class="compose"
        type="button"
        aria-label="添加好友"
        title="添加好友"
        @click="showAdd = true"
      >
        <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true">
          <path d="M8 3.5v9M3.5 8h9" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
        </svg>
      </button>
    </div>

    <!-- 好友面板 -->
    <template v-if="panel === 'friends'">
      <button class="entry" type="button" @click="panel = 'requests'">
        <span class="entry-icon" aria-hidden="true">
          <svg viewBox="0 0 20 20" width="18" height="18">
            <path
              d="M11.5 4.5h4a1.2 1.2 0 0 1 1.2 1.2v8.6a1.2 1.2 0 0 1-1.2 1.2h-4"
              fill="none"
              stroke="currentColor"
              stroke-width="1.3"
              stroke-linecap="round"
            />
            <path
              d="M8 6.2h4M8 10h4M8 13.8h4"
              stroke="currentColor"
              stroke-width="1.3"
              stroke-linecap="round"
              opacity="0.75"
            />
            <circle cx="5" cy="10" r="2.6" fill="none" stroke="currentColor" stroke-width="1.3" />
          </svg>
        </span>
        <span class="entry-label">新的朋友</span>
        <span v-if="friend.pendingCount > 0" class="badge">{{ friend.pendingCount }}</span>
        <span class="entry-arrow" aria-hidden="true">
          <svg viewBox="0 0 16 16" width="12" height="12">
            <path
              d="M6 3.5 10.5 8 6 12.5"
              fill="none"
              stroke="currentColor"
              stroke-width="1.4"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
          </svg>
        </span>
      </button>

      <div v-if="friend.friendsSorted.length > 0" class="list" role="list">
        <div
          v-for="item in friend.friendsSorted"
          :key="item.userId"
          class="row"
          :class="{ offline: !item.online }"
          role="listitem"
          :title="item.online ? '在线' : '离线'"
          @click="emit('chat', item.userId)"
        >
          <span class="avatar" aria-hidden="true">
            <AvatarBadge :avatar="item.avatar" :name="item.nickname" :size="36" shape="circle" />
          </span>
          <span class="meta">
            <span class="name">
              {{ item.nickname }}
              <span v-if="item.signature" class="sig">{{ item.signature }}</span>
            </span>
          </span>
          <button
            class="chat-entry"
            type="button"
            :aria-label="`与 ${item.nickname} 聊天`"
            title="发消息"
            @click.stop="emit('chat', item.userId)"
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
              <path
                d="M2.6 3.8h10.8a1.2 1.2 0 0 1 1.2 1.2v5a1.2 1.2 0 0 1-1.2 1.2H7.4l-2.9 2.4v-2.4H2.6a1.2 1.2 0 0 1-1.2-1.2v-5a1.2 1.2 0 0 1 1.2-1.2Z"
                fill="none"
                stroke="currentColor"
                stroke-width="1.3"
                stroke-linejoin="round"
              />
            </svg>
          </button>
          <span class="presence" :class="{ on: item.online }" aria-hidden="true" />
        </div>
      </div>

      <EmptyState
        v-else
        title="还没有好友"
        hint="点右上角「添加」，用对方完整的用户名搜索"
      >
        <template #art>
          <svg viewBox="0 0 64 64" width="64" height="64">
            <circle cx="26" cy="24" r="9" fill="none" stroke="currentColor" stroke-width="1.4" stroke-dasharray="4 4" />
            <path
              d="M12 48c0-7.5 6.3-12.5 14-12.5 3.2 0 6.1.8 8.5 2.3"
              fill="none"
              stroke="currentColor"
              stroke-width="1.4"
              stroke-linecap="round"
            />
            <circle cx="44" cy="44" r="8" fill="none" stroke="currentColor" stroke-width="1.4" />
            <path d="M44 40.5v7M40.5 44h7" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" />
          </svg>
        </template>
      </EmptyState>
    </template>

    <!-- 待处理面板 -->
    <template v-else>
      <p v-if="pendingError" class="pending-error" role="alert">{{ pendingError }}</p>
      <div v-if="requestsSorted.length > 0" class="list">
        <div v-for="req in requestsSorted" :key="req.fromUserId" class="request">
          <span class="avatar" aria-hidden="true">
            <AvatarBadge :avatar="req.avatar" :name="req.nickname" :size="36" shape="circle" />
          </span>
          <span class="meta">
            <span class="name">{{ req.nickname }}</span>
            <span class="msg">{{ req.message || '请求加为好友' }}</span>
            <span class="time">{{ timeLabel(req.ts) }}</span>
          </span>
          <span class="actions">
            <button
              class="btn primary"
              type="button"
              :disabled="busy.has(req.fromUserId)"
              @click="handle(req.fromUserId, 'accept')"
            >
              同意
            </button>
            <button
              class="btn ghost"
              type="button"
              :disabled="busy.has(req.fromUserId)"
              @click="handle(req.fromUserId, 'reject')"
            >
              拒绝
            </button>
          </span>
        </div>
      </div>

      <div v-else class="empty">
        <div class="empty-art" aria-hidden="true">
          <svg viewBox="0 0 64 64" width="64" height="64">
            <rect x="14" y="18" width="36" height="28" rx="8" fill="none" stroke="currentColor" stroke-width="1.4" />
            <path d="M26 32h12" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" opacity="0.6" />
          </svg>
        </div>
        <p class="empty-title">没有待处理的申请</p>
        <p class="empty-hint">有人申请加你为好友时，会出现在这里</p>
      </div>
    </template>

    <AddFriendDialog v-if="showAdd" @close="showAdd = false" @open-requests="panel = 'requests'" />
  </aside>
</template>

<style scoped>
.pending-error {
  margin: 0 var(--sp-4) var(--sp-2);
  font-size: var(--fs-sm);
  color: var(--danger);
}

.contacts {
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: var(--panel);
  border-right: 1px solid var(--border);
}

.head {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  padding: var(--sp-4) var(--sp-4) var(--sp-2);
  min-height: 40px;
}

.head h2 {
  flex: 1;
  font-size: var(--fs-lg);
  font-weight: 600;
}

.back,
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

.back:hover,
.compose:not(:disabled):hover {
  background: var(--panel-hover);
  color: var(--text);
}

/* 「新的朋友」入口行：一眼能找到，红点数复用导航栏的语义 */
.entry {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  margin: 0 var(--sp-3) var(--sp-2);
  padding: var(--sp-3);
  border-radius: var(--r-md);
  border: 1px solid var(--border);
  background: var(--bg-elevated);
  color: var(--text);
  text-align: left;
  transition: background var(--dur-fast) var(--ease);
}

.entry:hover {
  background: var(--panel-hover);
}

.entry-icon {
  display: grid;
  place-items: center;
  width: 32px;
  height: 32px;
  border-radius: var(--r-sm);
  background: var(--accent-soft);
  color: var(--accent);
}

.entry-label {
  flex: 1;
  font-size: var(--fs-md);
  font-weight: 500;
}

.badge {
  min-width: 18px;
  height: 18px;
  padding: 0 5px;
  display: grid;
  place-items: center;
  border-radius: var(--r-full);
  background: var(--danger);
  color: var(--on-accent);
  font-size: 11px;
  font-weight: 600;
}

.entry-arrow {
  color: var(--text-faint);
}

.list {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 0 var(--sp-2) var(--sp-3);
}

/* 好友行：离线整行退到次要色，在线状态点只做辅助 */
.row {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  padding: var(--sp-2) var(--sp-2);
  border-radius: var(--r-md);
  cursor: pointer;
  transition: background var(--dur-fast) var(--ease);
}

.row:hover {
  background: var(--panel-hover);
}

/*
 * 发消息按钮：始终占位、默认透明。
 * 用「不占位到占位」的 hover 展开会在鼠标划过时把整行文字挤歪，
 * 而这块栏最窄只有 240px，挤一下就很显眼。
 */
.chat-entry {
  display: grid;
  place-items: center;
  width: 24px;
  height: 24px;
  flex: none;
  border-radius: var(--r-sm);
  color: var(--text-dim);
  opacity: 0;
  transition:
    opacity var(--dur-fast) var(--ease),
    background var(--dur-fast) var(--ease),
    color var(--dur-fast) var(--ease);
}

.row:hover .chat-entry,
.chat-entry:focus-visible {
  opacity: 1;
}

.chat-entry:hover {
  background: var(--accent-soft);
  color: var(--accent);
}

.row.offline .avatar,
.row.offline .name {
  opacity: 0.45;
}

/* 头像是统一组件；这一层只负责尺寸与离线置灰（`opacity` 要作用在外层） */
.avatar {
  display: block;
  width: 36px;
  height: 36px;
  flex: none;
}

.meta {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
  flex: 1;
}

.name {
  font-size: var(--fs-md);
  font-weight: 500;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.sig {
  font-size: var(--fs-xs);
  font-weight: 400;
  color: var(--text-faint);
  margin-left: var(--sp-2);
}

.msg,
.time {
  font-size: var(--fs-xs);
  color: var(--text-faint);
}

.presence {
  width: 8px;
  height: 8px;
  border-radius: var(--r-full);
  background: var(--border-strong);
  flex: none;
}

.presence.on {
  background: var(--ok);
}

/* 申请行：头像 + 消息占第一行，动作按钮落到消息下方第二行。
   窄栏（240px）里把「同意/拒绝」放右边会把验证消息挤成三四字一行，
   换行断在词中间（"加个好/友"），所以动作按钮让位到下一行、与消息左对齐。 */
.request {
  display: grid;
  grid-template-columns: 36px minmax(0, 1fr);
  column-gap: var(--sp-3);
  row-gap: var(--sp-2);
  padding: var(--sp-3) var(--sp-2);
  border-radius: var(--r-md);
  transition: background var(--dur-fast) var(--ease);
}

.request:hover {
  background: var(--panel-hover);
}

.request .meta .msg {
  color: var(--text-dim);
  line-height: 1.5;
  white-space: normal;
  word-break: break-word;
}

.request .meta .time {
  margin-top: 2px;
}

.actions {
  display: flex;
  gap: var(--sp-2);
  grid-column: 2;
  justify-self: start;
}

.btn {
  padding: 5px var(--sp-3);
  border-radius: var(--r-sm);
  font-size: var(--fs-sm);
  font-weight: 500;
  border: 1px solid transparent;
  transition:
    background var(--dur-fast) var(--ease),
    color var(--dur-fast) var(--ease);
}

.btn:disabled {
  opacity: 0.55;
  cursor: default;
}

.btn.primary {
  background: var(--accent);
  color: var(--on-accent);
}

.btn.primary:not(:disabled):hover {
  background: var(--accent-hover);
}

.btn.ghost {
  border-color: var(--border-strong);
  color: var(--text-dim);
}

.btn.ghost:not(:disabled):hover {
  color: var(--text);
  background: var(--panel-hover);
}

</style>
