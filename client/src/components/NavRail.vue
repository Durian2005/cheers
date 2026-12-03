<script setup lang="ts">
/**
 * 左侧导航栏：消息 / 联系人 / 设置 + 底部登出。
 *
 * 选中态由 App 持有（中间栏跟着切视图），本组件只负责呈现与上报 navigate。
 * 「联系人」入口在有待处理申请时显示红点（FR-F5）：红点即时 +1 靠
 * friend store 监听 friend:req 推送，这里只读派生值。
 * 登出在底部（FR-A3）：断开常驻会话回登录页，是全应用唯一的登出入口。
 *
 * 依赖 store：auth（当前身份与登出动作）、friend（待处理数）。
 */
import { useAuthStore } from '../stores/auth'
import { useChatStore } from '../stores/chat'
import { useFriendStore } from '../stores/friend'

const auth = useAuthStore()
const chat = useChatStore()
const friend = useFriendStore()

type NavKey = 'chat' | 'contacts' | 'settings'

defineProps<{ active: NavKey }>()

const emit = defineEmits<{ navigate: [key: NavKey] }>()

/**
 * 各栏的角标数。
 *
 * 两栏语义不同但视觉一致（同一种「有事找你」）：消息栏是未读消息数，
 * 联系人栏是待处理申请数。设置栏没有角标。
 */
function badgeOf(key: NavKey): number {
  if (key === 'chat') return chat.unreadTotal
  if (key === 'contacts') return friend.pendingCount
  return 0
}

function badgeLabel(key: NavKey): string {
  return key === 'chat' ? '未读消息' : '待处理好友申请'
}

const items: { key: NavKey; label: string }[] = [
  { key: 'chat', label: '消息' },
  { key: 'contacts', label: '联系人' },
  { key: 'settings', label: '设置' },
]

function onLogout(): void {
  void auth.logout()
}
</script>

<template>
  <nav class="rail" aria-label="主导航">
    <button
      v-for="item in items"
      :key="item.key"
      class="item"
      type="button"
      :class="{ active: active === item.key }"
      :aria-current="active === item.key ? 'page' : undefined"
      :title="item.label"
      @click="emit('navigate', item.key)"
    >
      <span class="glyph" aria-hidden="true">
        <svg v-if="item.key === 'chat'" viewBox="0 0 20 20" width="20" height="20">
          <path
            d="M3.2 4.6h13.6a1.6 1.6 0 0 1 1.6 1.6v6.4a1.6 1.6 0 0 1-1.6 1.6H9.4l-3.6 3v-3H3.2a1.6 1.6 0 0 1-1.6-1.6V6.2a1.6 1.6 0 0 1 1.6-1.6Z"
            fill="none"
            stroke="currentColor"
            stroke-width="1.35"
            stroke-linejoin="round"
          />
        </svg>

        <svg v-else-if="item.key === 'contacts'" viewBox="0 0 20 20" width="20" height="20">
          <circle cx="8" cy="7.2" r="2.7" fill="none" stroke="currentColor" stroke-width="1.35" />
          <path
            d="M3 16.2c0-2.6 2.2-4.3 5-4.3s5 1.7 5 4.3"
            fill="none"
            stroke="currentColor"
            stroke-width="1.35"
            stroke-linecap="round"
          />
          <path
            d="M13.4 5.9a2.3 2.3 0 0 1 0 4.3M15.3 16.2c0-1.7-.6-2.9-1.7-3.6"
            fill="none"
            stroke="currentColor"
            stroke-width="1.35"
            stroke-linecap="round"
          />
        </svg>

        <svg v-else viewBox="0 0 20 20" width="20" height="20">
          <circle cx="10" cy="10" r="2.6" fill="none" stroke="currentColor" stroke-width="1.35" />
          <path
            d="M10 2.9v2.2M10 14.9v2.2M2.9 10h2.2M14.9 10h2.2M4.9 4.9l1.6 1.6M13.5 13.5l1.6 1.6M15.1 4.9l-1.6 1.6M6.5 13.5l-1.6 1.6"
            fill="none"
            stroke="currentColor"
            stroke-width="1.35"
            stroke-linecap="round"
          />
        </svg>
        <span
          v-if="badgeOf(item.key) > 0"
          class="dot"
          :aria-label="badgeLabel(item.key)"
        >
          {{ badgeOf(item.key) > 99 ? '99+' : badgeOf(item.key) }}
        </span>
      </span>
      <span class="label">{{ item.label }}</span>
    </button>

    <button
      class="item logout"
      type="button"
      :title="`退出 ${auth.nickname ?? '当前账号'}`"
      aria-label="登出"
      @click="onLogout"
    >
      <span class="glyph" aria-hidden="true">
        <svg viewBox="0 0 20 20" width="20" height="20">
          <path
            d="M8 3.5H5.2A1.7 1.7 0 0 0 3.5 5.2v9.6A1.7 1.7 0 0 0 5.2 16.5H8"
            fill="none"
            stroke="currentColor"
            stroke-width="1.35"
            stroke-linecap="round"
          />
          <path
            d="M12.5 6.5 16 10l-3.5 3.5M16 10H7.5"
            fill="none"
            stroke="currentColor"
            stroke-width="1.35"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
      </span>
      <span class="label">登出</span>
    </button>
  </nav>
</template>

<style scoped>
.rail {
  display: flex;
  flex-direction: column;
  gap: var(--sp-1);
  padding: var(--sp-2) 0;
  background: var(--bg-elevated);
  border-right: 1px solid var(--border);
}

/* 登出贴底：顶部是功能区，底部是身份动作 */
.logout {
  margin-top: auto;
}

.logout:hover {
  color: var(--danger);
  background: var(--danger-soft);
}

.item {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 2px;
  margin: 0 var(--sp-2);
  padding: var(--sp-2) 0 6px;
  border-radius: var(--r-sm);
  color: var(--text-faint);
  transition:
    color var(--dur-fast) var(--ease),
    background var(--dur-fast) var(--ease);
}

.item:hover {
  color: var(--text-dim);
  background: var(--panel);
}

.item.active {
  color: var(--accent);
  background: var(--accent-soft);
}

/* 只用胶囊底 + 主色图标表示选中，不再加左侧竖条：
   竖条要贴到窗口边缘才能对齐栅格，而无边框窗口下那条边看起来像被裁掉一角。 */

/* 红点的定位锚点；inline-flex 让 svg 与红点在行内紧贴 */
.glyph {
  position: relative;
  display: inline-flex;
}

.label {
  font-size: var(--fs-xs);
  letter-spacing: 0.02em;
}

/* 待处理红点：贴图标右上角，压在描边上也要可读（白字 + 语义底） */
.dot {
  position: absolute;
  top: -5px;
  right: -9px;
  min-width: 16px;
  height: 16px;
  padding: 0 4px;
  display: grid;
  place-items: center;
  border-radius: var(--r-full);
  background: var(--danger);
  color: var(--on-accent);
  font-size: 10px;
  font-weight: 600;
  line-height: 1;
  /* 入场有一个很短的弹入：红点突然出现容易被当成渲染残影 */
  animation: dot-in var(--dur-base) var(--ease);
}

@keyframes dot-in {
  from {
    transform: scale(0.4);
    opacity: 0;
  }
  to {
    transform: scale(1);
    opacity: 1;
  }
}
</style>
