<script setup lang="ts">
/**
 * 加好友弹层：搜索 → 结果 → 申请（FR-F1/F2）。
 *
 * 搜索防抖 300ms：搜索是高频输入框动作，每次击键都打一发请求既慢又吵。
 * 四种关系对应四种按钮形态（可添加 / 已是好友 / 等待验证 / 待我处理），
 * 添加成功后由 store 把关系改写为 pending_out，按钮随之变化。
 * 验证消息在点「添加」后行内展开（FR-F2：可附，≤100 字符，可选）。
 *
 * 依赖 store：friend（搜索 / 申请 / 待处理数）。
 */
import { ref } from 'vue'
import { useFriendStore, type SearchEntry } from '../stores/friend'
import AvatarBadge from './AvatarBadge.vue'

const emit = defineEmits<{ close: []; openRequests: [] }>()

const friend = useFriendStore()

const keyword = ref('')
/** 行内展开验证消息输入的目标（同一时刻只有一行在展开）。 */
const addingId = ref<string | null>(null)
const note = ref('')
const error = ref<string | null>(null)

let timer: ReturnType<typeof setTimeout> | undefined
function onInput(): void {
  clearTimeout(timer)
  timer = setTimeout(() => {
    void friend.search(keyword.value)
  }, 300)
}

function relationLabel(entry: SearchEntry): string {
  switch (entry.relation) {
    case 'friend':
      return '已是好友'
    case 'pending_out':
      return '等待验证'
    case 'pending_in':
      return '待我处理'
    default:
      return '添加'
  }
}

function isActionable(entry: SearchEntry): boolean {
  return entry.relation === 'none' || entry.relation === 'pending_in'
}

function startAdd(entry: SearchEntry): void {
  if (entry.relation === 'pending_in') {
    // 对方已申请我：正确的动作是去「新的朋友」同意，而不是再发一条反向申请。
    emit('close')
    emit('openRequests')
    return
  }

  error.value = null
  note.value = ''
  addingId.value = entry.userId
}

async function submitAdd(entry: SearchEntry): Promise<void> {
  if (note.value.length > 100) {
    error.value = '验证消息最多 100 个字符'
    return
  }

  const reply = await friend.addFriend(entry.userId, note.value)
  if (!reply.ok) {
    error.value = reply.message ?? '发送失败，请稍后重试'
    return
  }

  addingId.value = null
  note.value = ''
  error.value = null
}

function close(): void {
  emit('close')
}
</script>

<template>
  <div class="overlay" role="presentation" @click.self="close" @keydown.esc="close">
    <div class="dialog" role="dialog" aria-modal="true" aria-label="添加好友">
      <div class="head">
        <h3>添加好友</h3>
        <button class="close" type="button" aria-label="关闭" @click="close">
          <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
            <path
              d="M4 4l8 8M12 4l-8 8"
              stroke="currentColor"
              stroke-width="1.4"
              stroke-linecap="round"
            />
          </svg>
        </button>
      </div>

      <label class="search">
        <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
          <circle cx="7" cy="7" r="4.2" fill="none" stroke="currentColor" stroke-width="1.3" />
          <path d="M10.2 10.2 13.4 13.4" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
        </svg>
        <input
          v-model="keyword"
          type="text"
          placeholder="输入对方的账号编号，如 202600001"
          autofocus
          @input="onInput"
        />
      </label>

      <p v-if="error || friend.searchError" class="error" role="alert">{{ error || friend.searchError }}</p>

      <div class="results">
        <p v-if="friend.searchLoading" class="hint">搜索中…</p>

        <p
          v-else-if="!friend.searchError && keyword.trim().length > 0 && friend.searchEntries.length === 0"
          class="hint"
        >
          没有找到「{{ keyword.trim() }}」，确认一下拼写
        </p>

        <p v-else-if="keyword.trim().length === 0" class="hint">输入账号编号开始搜索</p>

        <div
          v-for="entry in friend.searchEntries"
          v-else
          :key="entry.userId"
          class="result"
        >
          <span class="avatar" aria-hidden="true">
            <AvatarBadge :avatar="entry.avatar" :name="entry.nickname" :size="34" shape="circle" />
          </span>
          <span class="meta">
            <span class="name">{{ entry.nickname }}</span>
            <!-- 昵称可以重名，编号不会：搜到人时把编号摆出来才能核对是不是同一个 -->
            <span v-if="entry.username" class="number">{{ entry.username }}</span>
          </span>

          <!-- 展开态：验证消息 + 发送 -->
          <span v-if="addingId === entry.userId" class="compose-note">
            <input
              v-model="note"
              type="text"
              maxlength="100"
              placeholder="验证消息（可选）"
              @keydown.enter="submitAdd(entry)"
            />
            <button class="btn primary" type="button" @click="submitAdd(entry)">发送</button>
            <button class="btn ghost" type="button" @click="addingId = null">取消</button>
          </span>

          <button
            v-else
            class="btn"
            :class="{ primary: isActionable(entry), ghost: !isActionable(entry) }"
            type="button"
            :disabled="entry.relation === 'friend' || entry.relation === 'pending_out'"
            @click="startAdd(entry)"
          >
            {{ relationLabel(entry) }}
          </button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.overlay {
  position: fixed;
  inset: 0;
  z-index: 50;
  display: grid;
  place-items: center;
  background: var(--overlay);
  /* 无边框窗口下 backdrop-filter 有性能毛刺，纯半透明遮罩就够 */
}

.dialog {
  width: 380px;
  max-width: calc(100vw - 48px);
  max-height: 480px;
  display: flex;
  flex-direction: column;
  background: var(--bg-elevated);
  border: 1px solid var(--border-strong);
  border-radius: var(--r-lg);
  box-shadow: var(--shadow-panel);
  animation: dialog-in var(--dur-base) var(--ease);
}

@keyframes dialog-in {
  from {
    transform: translateY(8px);
    opacity: 0;
  }
  to {
    transform: translateY(0);
    opacity: 1;
  }
}

.head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: var(--sp-4) var(--sp-4) var(--sp-2);
}

.head h3 {
  font-size: var(--fs-lg);
  font-weight: 600;
}

.close {
  display: grid;
  place-items: center;
  width: 26px;
  height: 26px;
  border-radius: var(--r-sm);
  color: var(--text-faint);
  transition:
    background var(--dur-fast) var(--ease),
    color var(--dur-fast) var(--ease);
}

.close:hover {
  background: var(--panel-hover);
  color: var(--text);
}

.search {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  margin: 0 var(--sp-4) var(--sp-2);
  padding: 0 var(--sp-3);
  height: 34px;
  border-radius: var(--r-sm);
  background: var(--panel);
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

.error {
  margin: 0 var(--sp-4) var(--sp-2);
  font-size: var(--fs-sm);
  color: var(--danger);
}

.results {
  flex: 1;
  min-height: 180px;
  overflow-y: auto;
  padding: 0 var(--sp-3) var(--sp-4);
}

.hint {
  padding: var(--sp-5) 0;
  text-align: center;
  font-size: var(--fs-sm);
  color: var(--text-faint);
}

.result {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  padding: var(--sp-2);
  border-radius: var(--r-md);
}

.result:hover {
  background: var(--panel);
}

.avatar {
  display: block;
  width: 34px;
  height: 34px;
  flex: none;
}

.meta {
  flex: 1;
  min-width: 0;
}

.name {
  font-size: var(--fs-md);
  font-weight: 500;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  display: block;
}

/* 编号与昵称同宽显示：编号是 9 位定长数字，等宽字体才不会跳字 */
.number {
  display: block;
  font-family: 'Cascadia Mono', 'Consolas', ui-monospace, monospace;
  font-size: var(--fs-xs);
  color: var(--text-faint);
  letter-spacing: 0.04em;
}

/* 行内展开：输入框 + 发送 + 取消，占满剩余宽度 */
.compose-note {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  flex: 1;
  min-width: 0;
}

.compose-note input {
  flex: 1;
  min-width: 0;
  height: 28px;
  padding: 0 var(--sp-2);
  border-radius: var(--r-sm);
  border: 1px solid var(--border-strong);
  background: var(--panel);
  font-size: var(--fs-sm);
  color: var(--text);
}

.compose-note input::placeholder {
  color: var(--text-faint);
}

.btn {
  padding: 5px var(--sp-3);
  border-radius: var(--r-sm);
  font-size: var(--fs-sm);
  font-weight: 500;
  border: 1px solid transparent;
  flex: none;
  transition:
    background var(--dur-fast) var(--ease),
    color var(--dur-fast) var(--ease);
}

.btn:disabled {
  opacity: 0.5;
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
