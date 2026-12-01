<script setup lang="ts">
/**
 * 主窗口外壳：标题栏 +（登录页 | 三栏主界面）+ 状态栏。
 *
 * 登录前是 AuthView（guest），登录成功（auth:login_result 事件）切到三栏；
 * 登出或凭据被拒时事件驱动地切回来。这一层只负责布局与切换，不含业务逻辑。
 * 三栏宽度与两条横条的高度全部来自 token，组件里不写死像素。
 */
import { onMounted } from 'vue'
import { storeToRefs } from 'pinia'
import TitleBar from './components/TitleBar.vue'
import AuthView from './views/AuthView.vue'
import NavRail from './components/NavRail.vue'
import SessionList from './components/SessionList.vue'
import ChatPane from './components/ChatPane.vue'
import StatusBar from './components/StatusBar.vue'
import { useAuthStore } from './stores/auth'
import { useFriendStore } from './stores/friend'
import { useConnectionStore } from './stores/connection'

const auth = useAuthStore()
const conn = useConnectionStore()
const friend = useFriendStore()
const { phase } = storeToRefs(auth)

onMounted(() => {
  // 事件监听只挂一次（store 内部有标志位）；不 await，监听挂上前的载荷本就没有
  void conn.init()
  void auth.init()
  void friend.init()
})
</script>

<template>
  <div class="shell">
    <TitleBar />
    <div class="shell-body">
      <template v-if="phase === 'authed'">
        <NavRail />
        <SessionList />
        <ChatPane />
      </template>
      <AuthView v-else class="auth-spread" />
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

/* 登录页独占整行 */
.auth-spread {
  grid-column: 1 / -1;
}

/* 窄窗口先把会话列表收窄，保住聊天区的最小可读宽度 */
@media (max-width: 1080px) {
  .shell-body {
    grid-template-columns: var(--rail-w) 240px 1fr;
  }
}
</style>
