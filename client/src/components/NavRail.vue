<script setup lang="ts">
/**
 * 左侧导航栏：消息 / 联系人 / 设置。
 *
 * 目前只有"消息"有内容，其余两栏留给 M2、M4；先做出来是为了定型信息架构，
 * 点击未实现的入口只切换高亮、不跳空白页，避免看起来像坏掉的按钮。
 */
import { ref } from 'vue'

type NavKey = 'chat' | 'contacts' | 'settings'

const active = ref<NavKey>('chat')

const items: { key: NavKey; label: string }[] = [
  { key: 'chat', label: '消息' },
  { key: 'contacts', label: '联系人' },
  { key: 'settings', label: '设置' },
]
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
      @click="active = item.key"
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
      </span>
      <span class="label">{{ item.label }}</span>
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

.label {
  font-size: var(--fs-xs);
  letter-spacing: 0.02em;
}
</style>
