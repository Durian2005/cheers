<script setup lang="ts">
/**
 * 统一头像块：内置头像（`a1`…`a12`）/ 图片 URL / 首字母兜底。
 *
 * 为什么要一个组件：头像在会话列表、聊天头、联系人、搜索结果、设置页五处出现，
 * 每处各写一遍 `v-if img / v-else 首字母` 的话，"内置头像 id 不是图片地址"
 * 这件事迟早有一处漏掉——表现为一个 404 破图，而它看起来像网络问题。
 *
 * 内置头像**不引二进制资源**（AGENTS §12 第 2 条：随包文件必须显式列出）。
 * 12 款 = 12 个底色 × 6 种图案循环，纯 CSS 底色 + 内联 SVG 描边。
 *
 * 依赖：无。纯展示组件，不读 store。
 */
import { computed } from 'vue'

const props = withDefaults(
  defineProps<{
    /** 头像标识：内置 id、图片 URL，或空（退回首字母）。 */
    avatar?: string | null
    /** 显示名，用于首字母与提示。 */
    name: string
    /** 边长（px）。 */
    size?: number
    /** 圆角形态：会话列表用 `rounded`，联系人列表用 `circle`。 */
    shape?: 'rounded' | 'circle'
  }>(),
  { avatar: null, size: 32, shape: 'rounded' },
)

/** 12 款底色，顺序即 `a1`…`a12`。中明度：白色描边在深浅主题下都清楚。 */
const AVATAR_COLORS = [
  '#4f7cff',
  '#13a8a8',
  '#36a86e',
  '#7f9a2e',
  '#d98b2b',
  '#d9603a',
  '#cf4a6e',
  '#8b5cf6',
  '#5b62d6',
  '#64748b',
  '#a9754f',
  '#2f7d8c',
]

/**
 * 6 种图案（viewBox 24×24），按头像序号循环。
 * 用描边而不是填充：同一张图形换个底色就是另一款，不需要 12 份素材。
 */
const AVATAR_PATHS = [
  'M12 4.4a7.6 7.6 0 1 0 0 15.2 7.6 7.6 0 0 0 0-15.2ZM12 10.4a1.6 1.6 0 1 0 0 3.2 1.6 1.6 0 0 0 0-3.2Z',
  'M7.6 6.6h8.8a1.6 1.6 0 0 1 1.6 1.6v8.8a1.6 1.6 0 0 1-1.6 1.6H7.6A1.6 1.6 0 0 1 6 17V8.2a1.6 1.6 0 0 1 1.6-1.6ZM12 9.6v4.8M9.6 12h4.8',
  'M12 5.4 19.2 18.2H4.8Z',
  'M12 4.4 19.6 12 12 19.6 4.4 12Z',
  'M5 13.6c2.4-4 4.9-4 7.3 0s4.9 4 7.3 0M7 9.2h4.2',
  'M5.4 16.8a9.2 9.2 0 0 1 13.2 0M8 13.6a5.8 5.8 0 0 1 8 0M10.4 10.6a2.6 2.6 0 0 1 3.2 0',
]

/** 内置头像序号（0 起）；非内置返回 -1。 */
const builtinIndex = computed(() => {
  const match = /^a(\d{1,2})$/.exec((props.avatar ?? '').trim())
  if (!match) return -1
  const index = Number(match[1]) - 1
  return index >= 0 && index < AVATAR_COLORS.length ? index : -1
})

/**
 * 是否按图片渲染。
 *
 * 只认明确的图片前缀：服务端的 `avatar` 可能是内置 id 或 `f:<fileId>`，
 * 把未知字符串当 URL 会发出一个必然 404 的请求。
 */
const isImage = computed(() => {
  if (builtinIndex.value >= 0) return false
  const value = (props.avatar ?? '').trim()
  return /^(data:|https?:|blob:|asset:|file:)/.test(value)
})

const initial = computed(() => {
  const trimmed = props.name.trim()
  return trimmed ? Array.from(trimmed)[0].toUpperCase() : '?'
})

const style = computed(() => ({
  '--avatar-size': `${props.size}px`,
  '--avatar-bg': builtinIndex.value >= 0 ? AVATAR_COLORS[builtinIndex.value] : 'var(--panel-active)',
  '--avatar-radius': props.shape === 'circle' ? '50%' : `${Math.round(props.size * 0.3)}px`,
}))
</script>

<template>
  <span class="avatar-badge" :style="style" :title="name" aria-hidden="true">
    <img v-if="isImage" :src="avatar ?? undefined" alt="" />
    <svg v-else-if="builtinIndex >= 0" viewBox="0 0 24 24" :width="size * 0.62" :height="size * 0.62">
      <path
        :d="AVATAR_PATHS[builtinIndex % AVATAR_PATHS.length]"
        fill="none"
        stroke="currentColor"
        stroke-width="1.5"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
    </svg>
    <template v-else>{{ initial }}</template>
  </span>
</template>

<style scoped>
.avatar-badge {
  display: grid;
  place-items: center;
  width: var(--avatar-size);
  height: var(--avatar-size);
  flex: none;
  border-radius: var(--avatar-radius);
  background: var(--avatar-bg);
  color: var(--text-dim);
  font-size: calc(var(--avatar-size) * 0.42);
  font-weight: 600;
  line-height: 1;
  overflow: hidden;
}

/* 内置头像的图案是白色描边：底色随时可能是任意一个 12 款色，白是唯一都成立的前景 */
.avatar-badge svg {
  color: var(--avatar-fg);
}

.avatar-badge img {
  width: 100%;
  height: 100%;
  object-fit: cover;
}
</style>
