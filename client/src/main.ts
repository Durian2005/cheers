import { createApp } from 'vue'
import { createPinia } from 'pinia'
import App from './App.vue'
import './styles/tokens.css'
import './styles/global.css'

// Pinia 现在就接上：T0.8 的连接状态、后续的会话与消息都要落在这里。
// 先立好 store 边界，避免以后从组件里往外抽状态时连带改动界面。
createApp(App).use(createPinia()).mount('#app')
