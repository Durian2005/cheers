<script setup lang="ts">
/**
 * 底部状态栏：连接状态 / 阶段 / 版本。
 *
 * T0.8 之后左端会由真实握手结果驱动（已连接 · N ms / 安全校验失败），
 * 现在固定显示"未连接"——状态栏写错比空着更糟，所以宁可先说实话。
 */
</script>

<template>
  <footer class="statusbar">
    <div class="left">
      <span class="dot" aria-hidden="true" />
      <span>未连接</span>
      <span class="sep" aria-hidden="true">·</span>
      <span class="dim">TLS 未建立</span>
    </div>
    <div class="right">
      <span class="dim">M0 骨架</span>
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
  padding: 0 var(--sp-3);
  background: var(--bg-elevated);
  border-top: 1px solid var(--border);
  font-size: var(--fs-xs);
  color: var(--text-dim);
}

.left,
.right {
  display: flex;
  align-items: center;
  gap: 6px;
}

.dot {
  width: 6px;
  height: 6px;
  border-radius: var(--r-full);
  background: var(--text-faint);
}

/* 未连接不给红点：红点是"出错了"，而初始状态只是"还没开始" */
.dim {
  color: var(--text-faint);
}

.sep {
  color: var(--border-strong);
}
</style>
