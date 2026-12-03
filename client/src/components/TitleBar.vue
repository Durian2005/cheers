<script setup lang="ts">
/**
 * 自绘标题栏。窗口设了 decorations: false，最小化/最大化/关闭全部由这里提供。
 *
 * 拖动与双击最大化交给 Tauri 的 drag region（`data-tauri-drag-region`），
 * 不自己监听 mousedown 算位移：系统级拖动才有多屏与高 DPI 下的正确行为。
 * 因此按钮上**不能**带该属性，否则点按钮会变成拖窗口。
 */
import { onMounted, onUnmounted, ref } from 'vue'
import { windowApi } from '../api/tauri'
import { STAGE } from '../stage'

/** 只影响按钮图标；真正的最大化状态由系统持有，这里是被动同步。 */
const maximized = ref(false)
let unsubscribe: (() => void) | null = null

async function syncMaximized(): Promise<void> {
  maximized.value = await windowApi.isMaximized()
}

onMounted(async () => {
  await syncMaximized()
  unsubscribe = await windowApi.onResized(syncMaximized)
})

onUnmounted(() => {
  unsubscribe?.()
  unsubscribe = null
})
</script>

<template>
  <header class="titlebar" data-tauri-drag-region>
    <div class="brand" data-tauri-drag-region>
      <span class="mark" aria-hidden="true">
        <svg viewBox="0 0 16 16" width="15" height="15">
          <path
            d="M4.4 6.1 8 3.5l3.6 2.6v5L8 13.7 4.4 11.1z"
            fill="none"
            stroke="currentColor"
            stroke-width="1.25"
            stroke-linejoin="round"
          />
          <circle cx="8" cy="8" r="1.4" fill="currentColor" />
        </svg>
      </span>
      <span class="name" data-tauri-drag-region>PeerLine</span>
      <span class="stage" data-tauri-drag-region :title="`当前里程碑：${STAGE.title}`">
        {{ STAGE.id }}
      </span>
    </div>

    <div class="controls">
      <button class="ctrl" type="button" aria-label="最小化" title="最小化" @click="windowApi.minimize()">
        <svg viewBox="0 0 10 10" width="10" height="10" aria-hidden="true">
          <path d="M1.3 5.5h7.4" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" />
        </svg>
      </button>

      <button
        class="ctrl"
        type="button"
        :aria-label="maximized ? '还原' : '最大化'"
        :title="maximized ? '还原' : '最大化'"
        @click="windowApi.toggleMaximize()"
      >
        <svg v-if="!maximized" viewBox="0 0 10 10" width="10" height="10" aria-hidden="true">
          <rect
            x="1.6"
            y="1.6"
            width="6.8"
            height="6.8"
            rx="1.1"
            fill="none"
            stroke="currentColor"
            stroke-width="1.1"
          />
        </svg>
        <svg v-else viewBox="0 0 10 10" width="10" height="10" aria-hidden="true">
          <path
            d="M3.1 2.2A1.2 1.2 0 0 1 4.3 1h3.4a1.2 1.2 0 0 1 1.2 1.2v3.4A1.2 1.2 0 0 1 7.7 6.8"
            fill="none"
            stroke="currentColor"
            stroke-width="1.1"
            stroke-linecap="round"
          />
          <rect
            x="1.3"
            y="3.4"
            width="5.3"
            height="5.3"
            rx="1.1"
            fill="none"
            stroke="currentColor"
            stroke-width="1.1"
          />
        </svg>
      </button>

      <button
        class="ctrl ctrl-close"
        type="button"
        aria-label="关闭"
        title="关闭"
        @click="windowApi.close()"
      >
        <svg viewBox="0 0 10 10" width="10" height="10" aria-hidden="true">
          <path
            d="M2 2l6 6M8 2l-6 6"
            stroke="currentColor"
            stroke-width="1.2"
            stroke-linecap="round"
          />
        </svg>
      </button>
    </div>
  </header>
</template>

<style scoped>
.titlebar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  background: var(--bg-elevated);
  border-bottom: 1px solid var(--border);
}

.brand {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  height: 100%;
  padding-left: var(--sp-3);
}

.mark {
  display: grid;
  place-items: center;
  width: 22px;
  height: 22px;
  border-radius: 7px;
  background: var(--accent-soft);
  color: var(--accent);
}

.name {
  font-size: var(--fs-sm);
  font-weight: 600;
  letter-spacing: 0.02em;
}

.stage {
  padding: 0 6px;
  font-size: var(--fs-xs);
  color: var(--text-dim);
  border: 1px solid var(--border);
  border-radius: var(--r-full);
  line-height: 16px;
}

.controls {
  display: flex;
  height: 100%;
}

.ctrl {
  display: grid;
  place-items: center;
  width: 46px;
  height: 100%;
  color: var(--text-dim);
  transition:
    background var(--dur-fast) var(--ease),
    color var(--dur-fast) var(--ease);
}

.ctrl:hover {
  background: var(--panel-hover);
  color: var(--text);
}

.ctrl:active {
  background: var(--panel-active);
}

/* 关闭键用系统惯例的红底：这是唯一一处允许破坏配色一致性的地方 */
.ctrl-close:hover {
  background: var(--danger);
  color: var(--on-accent);
}

.ctrl-close:active {
  background: var(--danger-active);
}
</style>
