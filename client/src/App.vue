<script setup lang="ts">
import { ref } from 'vue'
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
import { useChatStore } from './stores/chat'
import ContactsView from './components/ContactsView.vue'
import SettingsView from './views/SettingsView.vue'
import { useConnectionStore } from './stores/connection'
import { useSettingsStore } from './stores/settings'
import { useBurnStore } from './stores/burn'

const auth = useAuthStore()
const conn = useConnectionStore()
const friend = useFriendStore()
const chat = useChatStore()
const settingsStore = useSettingsStore()
const burnStore = useBurnStore()
const { phase } = storeToRefs(auth)

/** 中间栏当前显示哪一栏（NavRail 上报）。设置是独立视图，铺满右两栏。 */
const active = ref<NavKey>('chat')
type NavKey = 'chat' | 'contacts' | 'settings'

/**
 * 从联系人点某位好友 → 切到消息栏并打开会话。
 *
 * 顺序是「先 open 再切栏」：反过来的话聊天区会先渲染一帧空状态再跳内容，
 * 闪一下不说，切栏后的自动滚到底也会落在空容器上。
 */
function openChat(userId: string): void {
  void chat.open(userId)
  active.value = 'chat'
}

onMounted(async () => {
  // 事件监听只挂一次（store 内部有标志位）。这里**必须等它们挂完**：
  // 下面那句"还登着吗"靠 Rust 重放 `auth:login_result` 来恢复界面，
  // 监听没挂上时重放的事件直接丢掉，用户就白刷一次（回到登录页）。
  await Promise.all([
    conn.init(),
    auth.init(),
    friend.init(),
    chat.init(),
    // settings 也靠 `auth:login_result` 触发加载，与 auth 的监听顺序无关
    // （两条独立监听，各自收同一条事件）。
    settingsStore.init(),
    // 闪照：监听焚毁广播 + 登录后清理 24h 未查看的。
    burnStore.init(),
  ])

  // 页面是重载出来的（右键「刷新」/ F5 / WebView2 崩溃恢复）而会话还在 Rust 侧跑着时，
  // 直接接回主界面：重载清掉的只是 Pinia 那份副本，人并没有登出。
  await auth.resume()
})
</script>

<template>
  <div class="shell">
    <TitleBar />
    <div class="shell-body">
      <template v-if="phase === 'authed'">
        <NavRail :active="active" @navigate="active = $event" />

        <!-- 设置是独立视图：三栏布局下抽屉会挤压聊天区，而改字号时恰恰要看聊天区效果，
             用整页 + 返回按钮（改完回去看）比挤在一列里合理。 -->
        <SettingsView v-if="active === 'settings'" @back="active = 'chat'" />

        <template v-else>
          <SessionList v-if="active === 'chat'" @compose="active = 'contacts'" />
          <ContactsView v-else @chat="openChat" />
          <ChatPane />
        </template>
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
