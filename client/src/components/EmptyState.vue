<!--
  空态占位（AGENTS §5：空状态要有占位插画，且不许用 emoji 当图标）。

  抽成一个组件是因为原来三处（会话列表 / 联系人 / 聊天区）各写了一份
  完全相同的 `.empty / .empty-art / .empty-title / .empty-hint` 样式，
  改一处颜色要改三遍，而漏掉的那处只会在某个空态才看见。

  插画走 `#art` 插槽、由调用方给内联 SVG（`currentColor`，跟随明暗主题）；
  组件只管排版与语气色，不管画什么。
-->
<script setup lang="ts">
defineProps<{
  /** 主文案，一句话说清"这里为什么是空的"。 */
  title: string

  /** 补充说明：告诉用户下一步该做什么（可选）。 */
  hint?: string

  /**
   * 语气：`muted` 用于列表内的空态（小号、灰），
   * `stage` 用于整块内容区（大号、主色插画）。
   */
  tone?: 'muted' | 'stage'

  /** 操作按钮文案；给了才渲染按钮。 */
  action?: string
}>()

defineEmits<{
  /** 点了操作按钮。 */
  (event: 'action'): void
}>()
</script>

<template>
  <div class="empty" :class="tone ?? 'muted'">
    <div v-if="$slots.art" class="art" aria-hidden="true">
      <slot name="art" />
    </div>

    <p class="title">{{ title }}</p>
    <p v-if="hint" class="hint">{{ hint }}</p>

    <button v-if="action" class="action" type="button" @click="$emit('action')">
      {{ action }}
    </button>
  </div>
</template>

<style scoped>
.empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  text-align: center;
}

/* 列表内：撑满剩余高度，底部留白比顶部多一点（视觉重心略微上移更稳） */
.empty.muted {
  flex: 1;
  gap: var(--sp-1);
  padding: 0 var(--sp-5) var(--sp-6);
  color: var(--text-faint);
}

/* 内容区：整块居中，宽度收窄到 420px —— 再宽就成了横幅 */
.empty.stage {
  gap: var(--sp-3);
  max-width: 420px;
  padding: 0 var(--sp-6) var(--sp-7);
  margin: auto;
}

.art {
  margin-bottom: var(--sp-1);
}

.empty.muted .art {
  color: var(--text-faint);
  opacity: 0.75;
  margin-bottom: var(--sp-2);
}

.empty.stage .art {
  color: var(--accent);
  opacity: 0.55;
}

.title {
  font-size: var(--fs-md);
  font-weight: 500;
  color: var(--text-dim);
}

.empty.stage .title {
  font-size: var(--fs-lg);
  font-weight: 600;
  color: var(--text);
}

.hint {
  font-size: var(--fs-sm);
  line-height: 1.6;
  color: var(--text-faint);
}

.empty.stage .hint {
  line-height: 1.8;
  color: var(--text-dim);
}

.action {
  margin-top: var(--sp-2);
  padding: var(--sp-1) var(--sp-4);
  height: 28px;
  border-radius: var(--r-sm);
  border: 1px solid var(--border);
  color: var(--text-dim);
  font-size: var(--fs-sm);
  transition:
    background var(--dur-fast) var(--ease),
    color var(--dur-fast) var(--ease),
    border-color var(--dur-fast) var(--ease);
}

.action:hover {
  background: var(--accent-soft);
  border-color: var(--accent);
  color: var(--text);
}
</style>
