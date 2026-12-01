<script setup lang="ts">
/**
 * 底部状态栏：连接四态 / 瞬时提示 / 当前账号 / 地址与版本（FR-C4）。
 *
 * M1 起数据源是常驻会话的 `conn:state` / `conn:rtt` 事件，不再是手动探测——
 * 所以这里没有可点击的动作，只如实展示。四态用颜色与文案区分：
 * "重连中"（amber）必须和"未连接"（灰）不一样，否则用户看不出系统在自愈。
 *
 * 依赖 store：connection（状态）、auth（当前账号昵称）。
 */
import { useAuthStore } from '../stores/auth'
import { useConnectionStore } from '../stores/connection'
import { STAGE } from '../stage'

const conn = useConnectionStore()
const auth = useAuthStore()
</script>

<template>
  <footer class="statusbar">
    <div class="status" :class="conn.status" :title="`控制通道：${conn.label}`">
      <span class="dot" aria-hidden="true" />
      <span>{{ conn.label }}</span>
    </div>

    <div class="meta">
      <Transition name="swap" mode="out-in">
        <span v-if="conn.notice" key="notice" class="notice selectable">{{ conn.notice }}</span>
        <span v-else key="stage" class="dim">{{ STAGE.id }} {{ STAGE.title }}</span>
      </Transition>
    </div>

    <div class="right">
      <span v-if="auth.phase === 'authed'" class="user selectable">
        {{ auth.nickname ?? '已登录' }}
      </span>
      <span v-if="auth.phase === 'authed'" class="sep" aria-hidden="true">·</span>
      <span class="dim selectable">{{ conn.addr }}</span>
      <span class="sep" aria-hidden="true">·</span>
      <span>v0.1.0</span>
    </div>
  </footer>
</template>

<style scoped>
.statusbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--sp-3);
  padding: 0 var(--sp-2) 0 var(--sp-1);
  background: var(--bg-elevated);
  border-top: 1px solid var(--border);
  font-size: var(--fs-xs);
  color: var(--text-dim);
}

.status {
  display: flex;
  align-items: center;
  gap: 6px;
  height: 22px;
  padding: 0 var(--sp-2);
  border-radius: var(--r-sm);
  color: var(--text-dim);
}

.dot {
  width: 6px;
  height: 6px;
  border-radius: var(--r-full);
  background: var(--text-faint);
  transition: background var(--dur-fast) var(--ease);
}

/* 连接中与重连中都给呼吸感；颜色不同：前者主色，后者 warn */
.status.connecting .dot,
.status.reconnecting .dot {
  animation: pulse 900ms var(--ease) infinite alternate;
}

.status.connecting .dot {
  background: var(--accent);
}

.status.reconnecting {
  color: var(--warn);
}

.status.reconnecting .dot {
  background: var(--warn);
}

.status.connected {
  color: var(--text);
}

.status.connected .dot {
  background: var(--ok);
}

.meta {
  flex: 1;
  min-width: 0;
  text-align: center;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.notice {
  color: var(--text);
}

.right {
  display: flex;
  align-items: center;
  gap: 6px;
}

.user {
  color: var(--text);
}

.dim {
  color: var(--text-faint);
}

.sep {
  color: var(--border-strong);
}

/* 提示之间用极短的交叉淡入，避免文字突然跳变 */
.swap-enter-active,
.swap-leave-active {
  transition: opacity var(--dur-base) var(--ease);
}

.swap-enter-from,
.swap-leave-to {
  opacity: 0;
}

@keyframes pulse {
  from {
    opacity: 0.35;
  }
  to {
    opacity: 1;
  }
}
</style>
