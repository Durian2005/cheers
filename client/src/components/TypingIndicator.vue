<!--
  「正在输入…」提示（protocol §4.4）。

  只做一行小字 + 三个呼吸点，**不做成消息气泡**：输入提示是瞬时的界面状态，
  进消息流会把它变成一条"看得见、滚不走、重开还在"的假消息。

  三个点用 CSS 动画错峰呼吸；`prefers-reduced-motion` 下直接停成静态，
  否则对动效敏感的用户会被一个永远在跳的小东西持续干扰。
-->
<script setup lang="ts">
defineProps<{
  /** 对方昵称，用于读屏播报（`"甲 正在输入"`）。 */
  name: string
}>()
</script>

<template>
  <span class="typing" role="status" :aria-label="`${name} 正在输入`">
    <span class="dots" aria-hidden="true">
      <i />
      <i />
      <i />
    </span>
    <span class="text">正在输入…</span>
  </span>
</template>

<style scoped>
.typing {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  color: var(--accent);
  font-size: var(--fs-xs);
  line-height: 1;
}

.dots {
  display: inline-flex;
  align-items: center;
  gap: 3px;
}

.dots i {
  width: 3px;
  height: 3px;
  border-radius: var(--r-full);
  background: currentColor;
  opacity: 0.35;
  animation: typing-blink 1.2s var(--ease) infinite;
}

/* 错开 0.15s：三个点同相跳会像加载指示器，错相才像"有人在敲字" */
.dots i:nth-child(2) {
  animation-delay: 0.15s;
}

.dots i:nth-child(3) {
  animation-delay: 0.3s;
}

.text {
  /* 提示文案会随对端断线突然消失，给一点淡入，避免标题行整体跳一下 */
  animation: typing-fade var(--dur-base) var(--ease);
}

@keyframes typing-blink {
  0%,
  60%,
  100% {
    opacity: 0.28;
    transform: translateY(0);
  }
  30% {
    opacity: 1;
    transform: translateY(-1px);
  }
}

@keyframes typing-fade {
  from {
    opacity: 0;
  }
  to {
    opacity: 1;
  }
}

@media (prefers-reduced-motion: reduce) {
  .dots i,
  .text {
    animation: none;
    opacity: 0.75;
  }
}
</style>
