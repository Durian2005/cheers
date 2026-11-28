<script setup lang="ts">
/**
 * 底部状态栏：连接状态 / 瞬时提示 / 地址与版本。
 *
 * 左侧是一个按钮：点一下做一次控制通道探测（连上、验指纹、量 RTT）。
 * 三态用颜色与文案区分——"安全校验失败"必须和"连不上"看起来不一样，
 * 否则用户会以为只是服务没开。
 */
import { useConnectionStore } from '../stores/connection'

const conn = useConnectionStore()

function probe(): void {
  void conn.connect()
}
</script>

<template>
  <footer class="statusbar">
    <button
      class="status"
      type="button"
      :class="conn.status"
      :disabled="conn.status === 'connecting'"
      :title="conn.errorText ?? '点击探测服务端连通性（T0.8 为单次探测，M1 起改为常驻连接）'"
      @click="probe"
    >
      <span class="dot" aria-hidden="true" />
      <span>{{ conn.label }}</span>
    </button>

    <div class="meta">
      <Transition name="swap" mode="out-in">
        <span v-if="conn.notice" key="notice" class="notice selectable">{{ conn.notice }}</span>
        <span v-else-if="conn.fingerprint" key="fingerprint" class="dim selectable">
          指纹 {{ conn.fingerprint.slice(0, 16) }}…
        </span>
        <span v-else key="stage" class="dim">M0 骨架</span>
      </Transition>
    </div>

    <div class="right">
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
  transition:
    background var(--dur-fast) var(--ease),
    color var(--dur-fast) var(--ease);
}

.status:not(:disabled):hover {
  background: var(--panel-hover);
  color: var(--text);
}

.dot {
  width: 6px;
  height: 6px;
  border-radius: var(--r-full);
  background: var(--text-faint);
  transition: background var(--dur-fast) var(--ease);
}

/* 连接中给一点呼吸感：这是状态指示，不是装饰动画 */
.status.connecting .dot {
  background: var(--accent);
  animation: pulse 900ms var(--ease) infinite alternate;
}

.status.connected {
  color: var(--text);
}

.status.connected .dot {
  background: var(--ok);
}

.status.failed {
  color: var(--danger);
}

.status.failed .dot {
  background: var(--danger);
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
