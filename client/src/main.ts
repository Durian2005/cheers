import { createApp } from 'vue'
import { createPinia } from 'pinia'
import App from './App.vue'
import './styles/tokens.css'
import './styles/global.css'

/**
 * 关掉 WebView2 的原生右键菜单。
 *
 * 那是浏览器菜单：刷新 / 后退 / 另存为 / 打印 / 检查。这是桌面 IM，除"复制粘贴"
 * 之外没有一项成立；更糟的是「刷新」会重载页面，把 Pinia 里的会话与正在输入的
 * 草稿一起清掉（登录态现在能从 Rust 侧恢复，草稿恢复不了）。
 * 菜单项没法用 JS 单独删，只能整体不弹。
 *
 * 两处例外，因为那里要的正是系统级能力：
 * - 输入框（账号、密码、消息）里右键粘贴比 Ctrl+V 更顺手；
 * - 选中了文字（复制对方报出的账号编号、一段报错）时放行，让"复制"可用。
 *
 * 应用自己的右键菜单（删除某条消息 / 某个会话）由组件上的 `@contextmenu.prevent`
 * 处理，走的是这条监听之前的分支，不受影响。
 */
window.addEventListener('contextmenu', (event) => {
  const target = event.target as HTMLElement | null
  if (target?.closest('input, textarea, [contenteditable="true"]')) return
  if (window.getSelection()?.toString()) return
  event.preventDefault()
})

// Pinia 现在就接上：T0.8 的连接状态、后续的会话与消息都要落在这里。
// 先立好 store 边界，避免以后从组件里往外抽状态时连带改动界面。
createApp(App).use(createPinia()).mount('#app')
