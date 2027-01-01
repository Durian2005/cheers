<script setup lang="ts">
/**
 * 登录 / 注册页（FR-A1/A2/A5）。
 *
 * 左右分栏：左侧品牌区只讲"这是什么、为什么可信"；右侧表单区承载两个 tab。
 * 错误一律内联在输入框下方，不弹窗；表单本地校验先行（与服务端同一套规则，
 * 格式不对不会发起网络请求），服务端拒绝（1001/1002/1007）映射成文案。
 *
 * 登录是异步的：命令返回 ok 只代表会话已启动，去留由 `auth:login_result`
 * 事件决定（stores/auth.ts）。pending 期间按钮变"取消登录"——网络不通时
 * 会话会在后台一直重连，不给用户出口就会看起来像卡死。
 * 命令还在途（`loginSubmitting`）时按钮只显示"登录中…"、点了不算取消：
 * 会话尚未建起来，此刻"取消"只会留下孤儿连接。
 *
 * 依赖 store：auth（状态机）、connection（服务端地址默认值）。
 */
import { computed, ref, watch } from 'vue'
import { useAuthStore } from '../stores/auth'
import { useConnectionStore } from '../stores/connection'
// 品牌图标与窗口图标同源（assets/logo.png），换图标只改这一处资源。
import logoUrl from '../assets/logo.png'

const auth = useAuthStore()
const conn = useConnectionStore()

type Tab = 'login' | 'register'
const tab = ref<Tab>('login')

const serverAddr = ref(conn.addr)
/** 登录用的账号编号（服务端分配，如 `202600001`）。注册时不需要它。 */
const username = ref('')
const password = ref('')
const confirmPassword = ref('')
const nickname = ref('')

type FieldError = 'username' | 'password' | 'confirm' | 'nickname'
const fieldErrors = ref<Partial<Record<FieldError, string>>>({})

/**
 * 校验规则（与 Rust 侧 `validate_login` / `validate_registration` 同一口径）：
 * - 账号只要求**非空**：编号由服务端分配，客户端按"3–20 位字母数字"卡格式只会误伤
 *   编号体系上线前的历史账号，且格式本来就该由服务端判定（不区分「不存在」与「密码错」）；
 * - 密码 ≥ 8 位；注册时还要两次一致；
 * - 昵称 trim 后 1–24 字符。
 */
function validateFields(): boolean {
  const errors: Partial<Record<FieldError, string>> = {}

  if (tab.value === 'login' && username.value.trim().length === 0) {
    errors.username = '请输入账号编号'
  }
  if (password.value.length < 8) {
    errors.password = '密码至少 8 位'
  }
  if (tab.value === 'register') {
    if (confirmPassword.value !== password.value) {
      errors.confirm = '两次输入的密码不一致'
    }
    const trimmed = nickname.value.trim()
    if (trimmed.length < 1 || trimmed.length > 24) {
      errors.nickname = '昵称需为 1–24 个字符'
    }
  }

  fieldErrors.value = errors
  return Object.keys(errors).length === 0
}

/** 输入即清除该字段错误：提示"还在犯错"比"曾经犯过错"更讨人嫌。 */
function clearError(field: FieldError): void {
  if (fieldErrors.value[field]) {
    const next = { ...fieldErrors.value }
    delete next[field]
    fieldErrors.value = next
  }
}

// 切 tab 清掉所有残留：登录的报错出现在注册表单上会驴唇不对马嘴
watch(tab, () => {
  fieldErrors.value = {}
})

// 注册成功回到登录页：预填账号编号 + 一条成功提示（编号必须让他记下，这是唯一的登录凭据）
const registerNotice = computed(() =>
  auth.registeredUsername ? `注册成功，你的账号编号：${auth.registeredUsername}` : null,
)

/** 复制编号：9 位数字手抄时极易漏位错位，给一键复制。 */
const copied = ref(false)
async function copyAccount(): Promise<void> {
  const value = auth.registeredUsername
  if (!value) return
  try {
    await navigator.clipboard.writeText(value)
    copied.value = true
    window.setTimeout(() => (copied.value = false), 1500)
  } catch {
    // 剪贴板被拒（权限/非安全上下文）时不做兜底弹窗：编号已经在页面上，手动选中即可。
    copied.value = false
  }
}

/** 服务端拒绝码 → 文案。message 原文已友好，code 只做兜底。 */
function serverErrorMessage(code: string | undefined, message: string | undefined): string {
  switch (code) {
    case '1001':
      return message ?? '用户名或密码错误'
    case '1002':
      return message ?? '用户名已被占用'
    case '1007':
      return message ?? '输入格式不正确'
    case '1003':
      return '该连接已绑定其他身份，请重新打开应用'
    case '1008':
      return '服务端数据库暂不可用，请稍后重试（非网络问题）'
    case 'invalid_account':
      return '请输入服务端分配的账号编号'
    case 'invalid_password':
      return '密码至少 8 位'
    case 'invalid_nickname':
      return '昵称需为 1–24 个字符'
    case 'network':
      return '连不上服务端，确认服务已启动'
    case 'timeout':
      return '连接超时，检查地址与网络'
    case 'trust_storage':
      return '信任记录读取失败，请检查数据目录'
    case 'not_in_tauri':
      return '当前不在桌面外壳内运行'
    default:
      return message ?? `操作失败（${code ?? 'unknown'}）`
  }
}

/** 注册的表单级错误不进 store（注册没有异步事件回执），本地持有。 */
const formServerError = ref<string | null>(null)

/** 表单级错误（服务端拒绝 / 网络层失败 / 注册失败），显示在按钮上方。 */
const formError = computed(() => {
  if (auth.securityError) return auth.securityError
  if (auth.loginError) return serverErrorMessage(auth.loginError.code, auth.loginError.message)
  if (formServerError.value) return formServerError.value
  return null
})

const pending = computed(() => auth.loginPending && !auth.loginSubmitting)

async function submitLogin(): Promise<void> {
  if (auth.loginSubmitting) {
    // 命令还在途（本地校验 + 口令派生 + 建连），会话尚未建起来：重复点击直接忽略。
    // 这时若当成"取消"去 logout，随后建好的会话就成了没人认领的孤儿连接。
    return
  }
  if (pending.value) {
    // 第二次点击 = 取消。会话终止（offline）后 pending 由 store 复位。
    await auth.logout()
    return
  }
  if (!validateFields()) return

  const ok = await auth.login(serverAddr.value.trim(), username.value.trim(), password.value)
  if (ok) password.value = ''
}

async function submitRegister(): Promise<void> {
  if (!validateFields()) return

  // 只提交昵称与密码：账号编号由服务端分配（protocol §3.3）。
  const outcome = await auth.register(serverAddr.value.trim(), password.value, nickname.value)

  if (outcome.ok) {
    // 回登录页；编号已由 store 记下并预填，密码与确认密码清掉
    tab.value = 'login'
    password.value = ''
    confirmPassword.value = ''
    nickname.value = ''
    fieldErrors.value = {}
    username.value = auth.registeredUsername ?? ''
  } else {
    // 服务端拒绝挂在表单级；字段级错误保留现有逻辑
    fieldErrors.value = {}
    formServerError.value = serverErrorMessage(outcome.code, outcome.message)
  }
}

/**
 * 注册错误在重新输入 / 切 tab 时清掉，避免挂着旧错误吓人。
 */
watch([username, password, confirmPassword, nickname, serverAddr], () => {
  formServerError.value = null
})
watch(tab, () => {
  formServerError.value = null
})

function onSubmit(): void {
  void (tab.value === 'login' ? submitLogin() : submitRegister())
}
</script>

<template>
  <div class="auth">
    <aside class="brand">
      <div class="brand-mark">
        <img :src="logoUrl" alt="" />
      </div>
      <h1 class="brand-name">Cheers</h1>
      <p class="brand-slogan">消息直达对方，服务端不经手。</p>

      <ul class="features">
        <li>
          <span class="f-icon" aria-hidden="true">
            <svg viewBox="0 0 16 16" width="15" height="15">
              <rect x="3.4" y="7" width="9.2" height="6" rx="1.4" fill="none" stroke="currentColor" stroke-width="1.2" />
              <path d="M5.6 7V5.4a2.4 2.4 0 0 1 4.8 0V7" fill="none" stroke="currentColor" stroke-width="1.2" />
            </svg>
          </span>
          <span>全链路 TLS，证书指纹逐字节核对</span>
        </li>
        <li>
          <span class="f-icon" aria-hidden="true">
            <svg viewBox="0 0 16 16" width="15" height="15">
              <path d="M2.5 8.5 8 3l5.5 5.5M8 3v8.5" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" transform="rotate(135 8 8)" />
            </svg>
          </span>
          <span>聊天内容两端直连，不落服务端</span>
        </li>
        <li>
          <span class="f-icon" aria-hidden="true">
            <svg viewBox="0 0 16 16" width="15" height="15">
              <path d="M13.2 8a5.2 5.2 0 1 1-1.6-3.8M13.4 2.6v2.6h-2.6" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" />
            </svg>
          </span>
          <span>断线自动重连，恢复后自动重新登录</span>
        </li>
      </ul>

      <p class="brand-foot">口令在客户端派生后才传输 · 服务端只存二次哈希</p>
    </aside>

    <main class="form-area">
      <div class="card">
        <div class="tabs" role="tablist">
          <button
            class="tab"
            type="button"
            role="tab"
            :aria-selected="tab === 'login'"
            :class="{ active: tab === 'login' }"
            @click="tab = 'login'"
          >
            登录
          </button>
          <button
            class="tab"
            type="button"
            role="tab"
            :aria-selected="tab === 'register'"
            :class="{ active: tab === 'register' }"
            @click="tab = 'register'"
          >
            注册
          </button>
        </div>

        <Transition name="banner" mode="out-in">
          <div v-if="auth.securityError" key="sec" class="banner danger" role="alert">
            {{ auth.securityError }}
          </div>
          <!-- 注册成功：编号是唯一的登录凭据，必须原样摆出来、允许一键复制 -->
          <div v-else-if="registerNotice" key="reg" class="banner ok">
            <div>注册成功，你的账号编号</div>
            <div class="account-row">
              <code class="account">{{ auth.registeredUsername }}</code>
              <button type="button" class="copy" @click="copyAccount()">
                {{ copied ? '已复制' : '复制' }}
              </button>
            </div>
            <div class="banner-hint">已填入下方登录框。请记下它 —— 登录用的就是这串编号。</div>
          </div>
        </Transition>

        <form class="form" novalidate @submit.prevent="onSubmit">
          <label class="field">
            <span class="label">服务端地址</span>
            <input
              v-model="serverAddr"
              class="input mono"
              type="text"
              spellcheck="false"
              autocomplete="off"
            />
          </label>

          <!-- 账号编号只在登录时填；注册时由服务端分配，不该让用户自己起名 -->
          <Transition name="grow">
            <label v-if="tab === 'login'" class="field">
              <span class="label">账号编号</span>
              <input
                v-model="username"
                class="input mono"
                :class="{ invalid: fieldErrors.username }"
                type="text"
                spellcheck="false"
                autocomplete="username"
                placeholder="202600001"
                @input="clearError('username')"
              />
              <span v-if="fieldErrors.username" class="field-error">{{ fieldErrors.username }}</span>
            </label>
          </Transition>

          <label class="field">
            <span class="label">密码</span>
            <input
              v-model="password"
              class="input mono"
              :class="{ invalid: fieldErrors.password }"
              type="password"
              :autocomplete="tab === 'login' ? 'current-password' : 'new-password'"
              @input="clearError('password')"
            />
            <span v-if="fieldErrors.password" class="field-error">{{ fieldErrors.password }}</span>
          </label>

          <Transition name="grow">
            <label v-if="tab === 'register'" class="field">
              <span class="label">确认密码</span>
              <input
                v-model="confirmPassword"
                class="input mono"
                :class="{ invalid: fieldErrors.confirm }"
                type="password"
                autocomplete="new-password"
                @input="clearError('confirm')"
              />
              <span v-if="fieldErrors.confirm" class="field-error">{{ fieldErrors.confirm }}</span>
            </label>
          </Transition>

          <Transition name="grow">
            <label v-if="tab === 'register'" class="field">
              <span class="label">昵称</span>
              <input
                v-model="nickname"
                class="input"
                :class="{ invalid: fieldErrors.nickname }"
                type="text"
                :maxlength="24"
                placeholder="别人看到的名字，可重名、可随时改"
                @input="clearError('nickname')"
              />
              <span v-if="fieldErrors.nickname" class="field-error">{{ fieldErrors.nickname }}</span>
            </label>
          </Transition>

          <Transition name="grow">
            <div v-if="formError" class="form-error" role="alert">{{ formError }}</div>
          </Transition>

          <button class="submit" type="submit" :class="{ pending: pending, busy: auth.loginSubmitting }">
            <span v-if="tab === 'login'">
              {{
                auth.loginSubmitting
                  ? '登录中…'
                  : pending
                    ? '取消登录（连接中…）'
                    : '登 录'
              }}
            </span>
            <span v-else>创建账号</span>
          </button>
        </form>
      </div>
    </main>
  </div>
</template>

<style scoped>
.auth {
  display: grid;
  grid-template-columns: minmax(320px, 5fr) 7fr;
  height: 100%;
  overflow: hidden;
}

/* ---------- 品牌区 ---------- */

.brand {
  display: flex;
  flex-direction: column;
  justify-content: center;
  padding: var(--sp-6) var(--sp-7);
  background: var(--bg-elevated);
  border-right: 1px solid var(--border);
}

.brand-mark {
  width: 68px;
  height: 68px;
  margin-bottom: var(--sp-4);
}

.brand-mark img {
  width: 100%;
  height: 100%;
  display: block;
  object-fit: contain;
}

.brand-name {
  margin: 0;
  font-size: 26px;
  font-weight: 600;
  letter-spacing: 0.01em;
}

.brand-slogan {
  margin: var(--sp-2) 0 0;
  color: var(--text-dim);
  font-size: var(--fs-lg);
}

.features {
  list-style: none;
  margin: var(--sp-6) 0 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: var(--sp-3);
}

.features li {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  color: var(--text-dim);
  font-size: var(--fs-md);
}

.f-icon {
  color: var(--accent);
  display: grid;
  place-items: center;
  width: 30px;
  height: 30px;
  border-radius: var(--r-sm);
  background: var(--panel);
  border: 1px solid var(--border);
  flex: none;
}

.brand-foot {
  margin-top: var(--sp-7);
  font-size: var(--fs-xs);
  color: var(--text-faint);
}

/* ---------- 表单区 ---------- */

.form-area {
  display: grid;
  place-items: center;
  padding: var(--sp-6);
  overflow-y: auto;
}

.card {
  width: min(380px, 100%);
  padding: var(--sp-5);
  background: var(--panel);
  border: 1px solid var(--border);
  border-radius: var(--r-lg);
}

.tabs {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: var(--sp-1);
  padding: var(--sp-1);
  background: var(--bg);
  border-radius: var(--r-md);
  margin-bottom: var(--sp-4);
}

.tab {
  height: 34px;
  border-radius: var(--r-sm);
  color: var(--text-dim);
  transition:
    color var(--dur-fast) var(--ease),
    background var(--dur-fast) var(--ease);
}

.tab:hover {
  color: var(--text);
}

.tab.active {
  color: var(--text);
  background: var(--panel-active);
}

/* 横幅：安全错误 / 注册成功，插在 tab 与表单之间 */
.banner {
  margin-bottom: var(--sp-4);
  padding: var(--sp-2) var(--sp-3);
  border-radius: var(--r-sm);
  font-size: var(--fs-sm);
  line-height: 1.5;
}

.banner.danger {
  color: var(--danger);
  background: var(--danger-soft);
}

.banner.ok {
  color: var(--ok);
  background: var(--ok-soft);
}

/* 注册成功横幅里的编号：等宽 + 全选，手抄时不会漏字符 */
.account-row {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  margin-top: var(--sp-2);
}

.account {
  flex: 1;
  padding: 4px var(--sp-2);
  border-radius: var(--r-sm);
  background: var(--bg);
  border: 1px solid var(--border);
  font-family: var(--font-mono, ui-monospace, Consolas, monospace);
  font-size: var(--fs-md);
  letter-spacing: 0.06em;
  color: var(--text);
  user-select: all;
  overflow-wrap: anywhere;
}

.copy {
  flex: none;
  height: 26px;
  padding: 0 var(--sp-2);
  border-radius: var(--r-sm);
  border: 1px solid var(--border-strong);
  color: var(--text-dim);
  font-size: var(--fs-xs);
  transition:
    color var(--dur-fast) var(--ease),
    border-color var(--dur-fast) var(--ease);
}

.copy:hover {
  color: var(--text);
  border-color: var(--accent);
}

.banner-hint {
  margin-top: var(--sp-1);
  color: var(--text-dim);
  font-size: var(--fs-xs);
}

.form {
  display: flex;
  flex-direction: column;
  gap: var(--sp-4);
}

.field {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.label {
  font-size: var(--fs-sm);
  color: var(--text-dim);
}

.input {
  height: 38px;
  padding: 0 var(--sp-3);
  background: var(--bg);
  border: 1px solid var(--border);
  border-radius: var(--r-md);
  color: var(--text);
  font-size: var(--fs-md);
  transition:
    border-color var(--dur-fast) var(--ease),
    background var(--dur-fast) var(--ease);
}

.input:hover {
  border-color: var(--border-strong);
}

.input:focus {
  outline: none;
  border-color: var(--accent);
  background: var(--panel);
}

.input.invalid {
  border-color: var(--danger);
}

.input.invalid:focus {
  border-color: var(--danger);
}

.mono {
  font-family: var(--font-mono, ui-monospace, Consolas, monospace);
}

.field-error {
  font-size: var(--fs-xs);
  color: var(--danger);
}

.form-error {
  padding: var(--sp-2) var(--sp-3);
  border-radius: var(--r-sm);
  font-size: var(--fs-sm);
  color: var(--danger);
  background: var(--danger-soft);
}

.submit {
  height: 40px;
  border-radius: var(--r-md);
  background: var(--accent);
  color: var(--on-accent);
  font-size: var(--fs-md);
  font-weight: 500;
  letter-spacing: 0.04em;
  transition:
    background var(--dur-fast) var(--ease),
    transform var(--dur-fast) var(--ease);
}

.submit:hover {
  background: var(--accent-hover);
}

.submit:active {
  transform: translateY(1px);
}

/* pending 态是"取消"按钮，样式上退一档避免误以为还能再提交 */
.submit.pending {
  background: var(--panel-active);
  color: var(--text-dim);
}

.submit.pending:hover {
  background: var(--danger-soft);
  color: var(--danger);
}

/* 命令在途：按钮不可当"取消"用，视觉上压一档但不做危险色 hover */
.submit.busy {
  opacity: 0.72;
  cursor: progress;
}

.submit.busy:hover {
  background: var(--accent);
}

/* 横幅/字段的进出动效：高度参与过渡太抖，只做透明度 */
.grow-enter-active,
.grow-leave-active,
.banner-enter-active,
.banner-leave-active {
  transition: opacity var(--dur-base) var(--ease);
}

.grow-enter-from,
.grow-leave-to,
.banner-enter-from,
.banner-leave-to {
  opacity: 0;
}

/* 窄窗口：品牌区收成顶部横条 */
@media (max-width: 860px) {
  .auth {
    grid-template-columns: 1fr;
    grid-template-rows: auto 1fr;
    overflow-y: auto;
  }

  .brand {
    padding: var(--sp-5);
    border-right: none;
    border-bottom: 1px solid var(--border);
  }

  .features {
    margin-top: var(--sp-4);
  }

  .brand-foot {
    margin-top: var(--sp-4);
  }
}
</style>
