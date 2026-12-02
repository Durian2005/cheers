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
import { useConnectionStore } from './stores/connection'

const auth = useAuthStore()
const conn = useConnectionStore()
const friend = useFriendStore()
const chat = useChatStore()
const { phase } = storeToRefs(auth)

/** 中间栏当前显示哪一栏（NavRail 上报）。设置在 M4 落地前只显示占位。 */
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

onMounted(() => {
  // 事件监听只挂一次（store 内部有标志位）；不 await，监听挂上前的载荷本就没有
  void conn.init()
  void auth.init()
  void friend.init()
  void chat.init()
})
</script>

<template>
  <div class="shell">
    <TitleBar />
    <div class="shell-body">
      <template v-if="phase === 'authed'">
        <NavRail :active="active" @navigate="active = $event" />
        <SessionList v-if="active === 'chat'" @compose="active = 'contacts'" />
        <ContactsView v-else-if="active === 'contacts'" @chat="openChat" />
        <aside v-else class="settings-hold">
          <div class="hold-art" aria-hidden="true">
            <svg viewBox="0 0 64 64" width="64" height="64">
              <circle cx="32" cy="32" r="12" fill="none" stroke="currentColor" stroke-width="1.4" stroke-dasharray="4 4" />
              <path d="M32 12v6M32 46v6M12 32h6M46 32h6" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
            </svg>
          </div>
          <p class="hold-title">设置</p>
          <p class="hold-hint">外观与消息偏好将在后续版本开放</p>
        </aside>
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

.settings-hold {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: var(--sp-1);
  background: var(--panel);
  border-right: 1px solid var(--border);
  color: var(--text-faint);
  text-align: center;
  padding: 0 var(--sp-5);
}

.hold-art {
  opacity: 0.75;
  margin-bottom: var(--sp-2);
}

.hold-title {
  font-size: var(--fs-md);
  font-weight: 500;
  color: var(--text-dim);
}

.hold-hint {
  font-size: var(--fs-sm);
  line-height: 1.6;
}

/* 窄窗口先把会话列表收窄，保住聊天区的最小可读宽度 */
@media (max-width: 1080px) {
  .shell-body {
    grid-template-columns: var(--rail-w) 240px 1fr;
  }
}
</style>
