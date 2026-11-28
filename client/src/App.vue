<script setup lang="ts">
/**
 * 主窗口外壳：标题栏 + 三栏（导航 / 会话列表 / 会话区）+ 状态栏。
 *
 * 这一层只负责布局与尺寸分配，不含业务逻辑；T0.8 起各栏内部再接入真实数据。
 * 三栏宽度与两条横条的高度全部来自 token，组件里不写死像素。
 */
import TitleBar from './components/TitleBar.vue'
import NavRail from './components/NavRail.vue'
import SessionList from './components/SessionList.vue'
import ChatPane from './components/ChatPane.vue'
import StatusBar from './components/StatusBar.vue'
</script>

<template>
  <div class="shell">
    <TitleBar />
    <div class="shell-body">
      <NavRail />
      <SessionList />
      <ChatPane />
    </div>
    <StatusBar />
  </div>
</template>

<style scoped>
.shell {
  display: grid;
  grid-template-rows: var(--titlebar-h) 1fr var(--statusbar-h);
  height: 100vh;
  background: var(--bg);
  color: var(--text);
  font-size: var(--fs-md);
}

.shell-body {
  display: grid;
  grid-template-columns: var(--rail-w) var(--list-w) 1fr;
  /* 不写 min-height: 0，网格子项的最小内容高度会把滚动区撑出可视范围 */
  min-height: 0;
  overflow: hidden;
}

/* 窄窗口先把会话列表收窄，保住聊天区的最小可读宽度 */
@media (max-width: 1080px) {
  .shell-body {
    grid-template-columns: var(--rail-w) 240px 1fr;
  }
}
</style>
