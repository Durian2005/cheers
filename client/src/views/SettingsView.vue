<script setup lang="ts">
/**
 * 设置页（T4.6）：个人资料 / 账号安全 / 外观 / 消息 / 关于。
 *
 * 五个分组的边界：
 * - **个人资料**走服务端（`PROFILE_UPDATE` 70/71），影响好友看到的样子；
 * - **账号安全**改密码走服务端（`CHANGE_PASSWORD` 74/75）：成功后服务端作废 token，
 *   界面回登录页——这不是"保存失败"，而是本来就该重新登录；
 * - **外观与消息**只存本地 `settings` 集合（决策 D10），只影响这台机器；
 * - **关于**是只读信息，其中证书指纹来自 Rust（`identity_fingerprint`），前端不自己算。
 *
 * 交互约定：
 * - 外观与消息**改动即生效、即写库**，没有保存按钮；
 * - 个人资料有保存按钮，因为一次提交三项、且要等服务端校验；
 * - 三种反馈都必须有：进行中（按钮 loading）、失败（内联红字）、成功（1.5s 淡出）。
 *   缺任何一种，用户就分不清"点了没反应"和"保存成功了"。
 *
 * 依赖 store：auth（当前资料与回写）、settings（外观与消息偏好）。
 */
import { computed, onMounted, ref, watch } from 'vue'
import { appVersion, identityFingerprint, profileUpdate } from '../api/tauri'
import { playNotify } from '../audio'
import { useAuthStore } from '../stores/auth'
import { useChatStore } from '../stores/chat'
import { BASE_FONT_SIZE, useSettingsStore } from '../stores/settings'
import AvatarBadge from '../components/AvatarBadge.vue'
// 关于页的品牌图标与窗口图标同源，换图标只改这一处资源。
import logoUrl from '../assets/logo.png'

const emit = defineEmits<{ back: [] }>()

const auth = useAuthStore()
const settings = useSettingsStore()
const chat = useChatStore()

/**
 * 账号编号是只读的：由服务端分配，且是口令盐的派生输入——改它等于换一个账号。
 * 这里只负责"看得见 + 抄得走"，没有任何修改入口。
 */
const copiedNumber = ref(false)
async function copyAccountNumber(): Promise<void> {
  const value = auth.accountNumber
  if (!value) return
  try {
    await navigator.clipboard.writeText(value)
    copiedNumber.value = true
    window.setTimeout(() => (copiedNumber.value = false), 1500)
  } catch {
    // 剪贴板被拒（权限/非安全上下文）时不做兜底弹窗：编号已经在页面上，手动选中即可。
    copiedNumber.value = false
  }
}

type TabKey = 'profile' | 'security' | 'appearance' | 'message' | 'about'

const tab = ref<TabKey>('profile')

const groups: { key: TabKey; label: string; hint: string }[] = [
  { key: 'profile', label: '个人资料', hint: '昵称、签名与头像，好友能看到' },
  { key: 'security', label: '账号安全', hint: '修改登录密码' },
  { key: 'appearance', label: '外观', hint: '主题、字号与聊天背景' },
  { key: 'message', label: '消息', hint: '提示音与发送键' },
  { key: 'about', label: '关于', hint: '版本、架构与本机证书' },
]

const activeGroup = computed(() => groups.find((item) => item.key === tab.value) ?? groups[0])

// ---------------------------------------------------------------------------
// 个人资料
// ---------------------------------------------------------------------------

/** 12 款内置头像 id（与上传照片并存，见 ADR-013）。 */
const AVATAR_IDS = ['a1', 'a2', 'a3', 'a4', 'a5', 'a6', 'a7', 'a8', 'a9', 'a10', 'a11', 'a12']

/** 自定义头像的输出边长（px）。界面最大只显示约 72 px，160 够 2× DPI。 */
const AVATAR_PX = 160
/** 首选 JPEG 质量；超限时逐档下调，而不是直接拒绝。 */
const AVATAR_QUALITIES = [0.78, 0.7, 0.62, 0.5]
/** 与服务端 `MaxAvatarLength`、Rust 侧 `MAX_AVATAR_LEN` 同口径（48 KB）。 */
const AVATAR_MAX_LEN = 48 * 1024
/** 原图大小上限：再大只是白等 canvas 解码，压缩后反正只有十几 KB。 */
const PHOTO_MAX_BYTES = 20 * 1024 * 1024

const nickname = ref(auth.nickname ?? '')
const signature = ref(auth.signature ?? '')
const avatar = ref(auth.avatar ?? '')

const fileInput = ref<HTMLInputElement | null>(null)
const processingPhoto = ref(false)
/** 选图/压缩失败的内联提示，与 `profileError` 分开：一个说"这张图不行"，一个说"保存失败"。 */
const photoError = ref('')

function pickPhoto(): void {
  if (processingPhoto.value) return
  photoError.value = ''
  fileInput.value?.click()
}

async function onPhotoPicked(event: Event): Promise<void> {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  // 立刻清空：否则用户第二次选同一个文件不会触发 change，看起来像"点了没反应"。
  input.value = ''
  if (!file) return

  photoError.value = ''
  processingPhoto.value = true
  try {
    avatar.value = await compressPhoto(file)
  } catch (err) {
    photoError.value = err instanceof Error ? err.message : String(err)
  } finally {
    processingPhoto.value = false
  }
}

/**
 * 把用户选的照片压成正方形 data URI。
 *
 * 两个刻意的选择：
 * 1. **居中裁正方形**而不是拉伸——头像容器是 `object-fit: cover`，拉伸会把人脸压扁；
 * 2. 超限时**逐档降质量**而不是拒绝。用户看到的应该是"头像糊一点"，
 *    而不是"这张照片不能用"，后者会让人反复换图却不知道问题在哪。
 *
 * 输出固定 JPEG：服务端白名单里还有 png/webp，但照片转 JPEG 体积最小，
 * 且避免把带透明通道的 png 变成黑底。
 */
async function compressPhoto(file: File): Promise<string> {
  if (!/^image\/(jpeg|png|webp)$/.test(file.type)) {
    throw new Error('只支持 jpg / png / webp 图片')
  }
  if (file.size > PHOTO_MAX_BYTES) {
    throw new Error('图片超过 20 MB，请先裁剪或压缩')
  }

  const bitmap = await createImageBitmap(file)
  try {
    const side = Math.min(bitmap.width, bitmap.height)
    if (side < 32) {
      throw new Error('图片太小，至少需要 32×32')
    }

    const canvas = document.createElement('canvas')
    canvas.width = AVATAR_PX
    canvas.height = AVATAR_PX
    const ctx = canvas.getContext('2d')
    if (!ctx) throw new Error('当前环境不支持图片处理')

    ctx.imageSmoothingEnabled = true
    ctx.imageSmoothingQuality = 'high'
    ctx.drawImage(
      bitmap,
      (bitmap.width - side) / 2,
      (bitmap.height - side) / 2,
      side,
      side,
      0,
      0,
      AVATAR_PX,
      AVATAR_PX,
    )

    for (const quality of AVATAR_QUALITIES) {
      const url = canvas.toDataURL('image/jpeg', quality)
      if (url.length <= AVATAR_MAX_LEN) return url
    }
    throw new Error('图片细节过多，换一张试试')
  } finally {
    bitmap.close?.()
  }
}

const savingProfile = ref(false)
/** 保存失败的内联提示。 */
const profileError = ref('')
/** 保存成功的短暂提示（1.5s 后淡出）。 */
const savedFlash = ref(false)
let flashTimer: ReturnType<typeof setTimeout> | null = null

/** 按码点计数，与 Rust 侧 `chars().count()` 同口径（`len` 会把一个汉字算成 3）。 */
function charCount(value: string): number {
  return Array.from(value).length
}

const nicknameLength = computed(() => charCount(nickname.value.trim()))
const signatureLength = computed(() => charCount(signature.value.trim()))

const nicknameInvalid = computed(
  () => nicknameLength.value < 1 || nicknameLength.value > 24,
)
const signatureInvalid = computed(() => signatureLength.value > 60)

/** 与当前身份相比是否有改动。无改动时保存按钮禁用（避免空 `PROFILE_UPDATE` 换回 1007）。 */
const profileDirty = computed(
  () =>
    nickname.value.trim() !== (auth.nickname ?? '') ||
    signature.value.trim() !== (auth.signature ?? '') ||
    avatar.value !== (auth.avatar ?? ''),
)

const canSaveProfile = computed(
  () => profileDirty.value && !savingProfile.value && !nicknameInvalid.value && !signatureInvalid.value,
)

async function saveProfile(): Promise<void> {
  if (!canSaveProfile.value) return

  profileError.value = ''
  savingProfile.value = true

  // 只发改动字段：服务端把缺省理解为"不动"，全量提交会把"我刚改的昵称"
  // 和"打开页面时的旧签名"一起写回去。
  const patch: { nickname?: string; signature?: string; avatar?: string } = {}
  const nextNickname = nickname.value.trim()
  const nextSignature = signature.value.trim()

  if (nextNickname !== (auth.nickname ?? '')) patch.nickname = nextNickname
  if (nextSignature !== (auth.signature ?? '')) patch.signature = nextSignature
  if (avatar.value !== (auth.avatar ?? '')) patch.avatar = avatar.value

  try {
    const result = await profileUpdate(patch)

    if (!result.ok) {
      // 服务端拒绝与本地校验失败共用一处提示：用户只需要知道"没保存成功、为什么"。
      profileError.value = result.message ?? '资料未能保存，请稍后重试'
      return
    }

    // 用服务端回传的落库值覆盖本地身份；没带回 `user` 时用刚提交的值兜底。
    auth.applyProfile(
      result.user ?? {
        nickname: nextNickname,
        avatar: avatar.value || null,
        signature: nextSignature || null,
      },
    )

    savedFlash.value = true
    if (flashTimer) clearTimeout(flashTimer)
    flashTimer = setTimeout(() => {
      savedFlash.value = false
    }, 1500)
  } finally {
    savingProfile.value = false
  }
}

// 身份被外部更新（例如重连后登录成功）时同步输入框，避免"显示的旧值把新值覆盖回去"。
watch(
  () => [auth.nickname, auth.signature, auth.avatar] as const,
  ([nextNickname, nextSignature, nextAvatar]) => {
    if (savingProfile.value) return
    nickname.value = nextNickname ?? ''
    signature.value = nextSignature ?? ''
    avatar.value = nextAvatar ?? ''
    profileError.value = ''
  },
)

// ---------------------------------------------------------------------------
// 账号安全：改密码（74/75）
// ---------------------------------------------------------------------------

const oldPassword = ref('')
const newPassword = ref('')
const confirmPassword = ref('')
const changingPassword = ref(false)
const passwordError = ref<string | null>(null)

const newPasswordTooShort = computed(
  () => newPassword.value.length > 0 && newPassword.value.length < 8,
)

const confirmMismatch = computed(
  () => confirmPassword.value.length > 0 && confirmPassword.value !== newPassword.value,
)

/** 三个字段都合规才放开按钮：让用户先看到红字提示，而不是点了才被拒。 */
const canChangePassword = computed(
  () =>
    !changingPassword.value &&
    oldPassword.value.length > 0 &&
    newPassword.value.length >= 8 &&
    confirmPassword.value === newPassword.value &&
    newPassword.value !== oldPassword.value,
)

/** 原因码 → 文案。本地校验码与服务端协议码共用这一张表，界面只有一处改文案。 */
function passwordErrorMessage(code?: string, fallback?: string): string {
  switch (code) {
    case 'invalid_password':
      return '新密码至少 8 位'
    case 'same_password':
      return '新密码不能与旧密码相同'
    case '1001':
      return '当前密码不正确'
    case '1007':
      return fallback ?? '密码格式不合法'
    case '1003':
      return '登录已失效，请重新登录'
    case '1008':
      return fallback ?? '服务端数据库暂不可用，请稍后重试'
    case 'network':
    case 'timeout':
    case 'connection_lost':
      return '连接不可用，请确认服务端在运行后重试'
    default:
      return fallback ?? '修改失败，请稍后再试'
  }
}

async function submitPassword(): Promise<void> {
  if (!canChangePassword.value) return

  changingPassword.value = true
  passwordError.value = null

  try {
    const outcome = await auth.changePassword(oldPassword.value, newPassword.value)
    if (outcome.ok) {
      // auth.phase 已切成 guest：App.vue 会把整块界面换成登录页，这里不必再 emit('back')。
      return
    }
    passwordError.value = passwordErrorMessage(outcome.code, outcome.message)
  } catch (err) {
    passwordError.value = String(err)
  } finally {
    changingPassword.value = false
  }
}

// ---------------------------------------------------------------------------
// 外观 / 消息（本地设置）
// ---------------------------------------------------------------------------

/** 设置写入失败的内联提示。 */
const settingsError = ref('')

async function applyTheme(theme: 'dark' | 'light'): Promise<void> {
  settingsError.value = ''
  const result = await settings.update({ theme })
  if (!result.ok) settingsError.value = result.message ?? '设置保存失败'
}

async function applyWallpaper(wallpaper: 'plain' | 'grid' | 'tint'): Promise<void> {
  settingsError.value = ''
  const result = await settings.update({ wallpaper })
  if (!result.ok) settingsError.value = result.message ?? '设置保存失败'
}

/**
 * 字号用 `change` 而不是 `input` 落库：拖滑条时 `input` 每像素触发一次，
 * 会把写库和 DOM 重排都拉满；`change` 只在松手时写一次，拖动过程仍由本地即时预览。
 */
async function commitFontSize(event: Event): Promise<void> {
  const value = Number((event.target as HTMLInputElement).value)
  settingsError.value = ''
  const result = await settings.update({ fontSize: value })
  if (!result.ok) settingsError.value = result.message ?? '设置保存失败'
}

/** 当前字号（未加载时用 Rust 侧同源的基准值 13，与 CSS 缺省一致）。 */
const fontSize = computed(() => settings.current?.fontSize ?? BASE_FONT_SIZE)

/** 拖动中的预览：只改 CSS 变量，不写库。 */
function previewFontSize(event: Event): void {
  const value = Number((event.target as HTMLInputElement).value)
  document.documentElement.style.setProperty('--fs-scale', String(value / BASE_FONT_SIZE))
}

async function toggleSound(): Promise<void> {
  const next = !(settings.current?.soundOn ?? true)
  settingsError.value = ''
  const result = await settings.update({ soundOn: next })
  if (!result.ok) {
    settingsError.value = result.message ?? '设置保存失败'
    return
  }
  // 打开时立刻响一次：让用户当场听到"开的是什么声音"，不用等别人发消息。
  if (next) playNotify()
}

async function applySendKey(sendKey: 'Enter' | 'Ctrl+Enter'): Promise<void> {
  settingsError.value = ''
  const result = await settings.update({ sendKey })
  if (!result.ok) settingsError.value = result.message ?? '设置保存失败'
}

// ---------------------------------------------------------------------------
// 清空全部聊天记录（本机）
// ---------------------------------------------------------------------------

const clearingAll = ref(false)
/** 第一次点击只是"进入待确认"，5 秒内再点一次才真的清空。 */
const clearArmed = ref(false)
const clearDone = ref(false)
const clearError = ref<string | null>(null)
let disarmTimer: number | undefined

function onClearAll(): void {
  if (clearingAll.value) return

  if (!clearArmed.value) {
    clearArmed.value = true
    clearError.value = null
    window.clearTimeout(disarmTimer)
    // 5 秒内没再点就撤销，避免"以为点了一次是取消"，回头发现按钮还举着。
    disarmTimer = window.setTimeout(() => {
      clearArmed.value = false
    }, 5000)
    return
  }

  window.clearTimeout(disarmTimer)
  void runClearAll()
}

async function runClearAll(): Promise<void> {
  clearingAll.value = true
  clearError.value = null
  try {
    const reply = await chat.clearAllMessages()
    if (reply.ok) {
      clearArmed.value = false
      clearDone.value = true
      window.setTimeout(() => {
        clearDone.value = false
      }, 1800)
    } else {
      clearError.value = reply.message ?? '清空失败'
    }
  } catch (err) {
    clearError.value = String(err)
  } finally {
    clearingAll.value = false
  }
}

// ---------------------------------------------------------------------------
// 关于
// ---------------------------------------------------------------------------

const version = ref('')
const fingerprint = ref<string | null>(null)
const fingerprintCopied = ref(false)

/** 指纹分组显示（`AB:CD:…`）：64 位连在一起没法人工核对。 */
const fingerprintGrouped = computed(() => {
  if (!fingerprint.value) return ''
  return (fingerprint.value.toUpperCase().match(/.{1,2}/g) ?? []).join(':')
})

/** 日志里对的是前 8 位，人工核对要完整值——两处都给。 */
const fingerprintShort = computed(() => fingerprint.value?.slice(0, 8) ?? '')

async function copyFingerprint(): Promise<void> {
  if (!fingerprint.value) return
  try {
    await navigator.clipboard.writeText(fingerprint.value)
  } catch {
    // WebView 里剪贴板 API 可能因权限被拒：退回到隐藏 textarea + execCommand，
    // 这比"复制按钮点了没反应"诚实。
    const area = document.createElement('textarea')
    area.value = fingerprint.value
    area.style.position = 'fixed'
    area.style.opacity = '0'
    document.body.appendChild(area)
    area.select()
    document.execCommand('copy')
    document.body.removeChild(area)
  }

  fingerprintCopied.value = true
  setTimeout(() => {
    fingerprintCopied.value = false
  }, 1500)
}

onMounted(async () => {
  version.value = (await appVersion()) ?? '开发模式'
  fingerprint.value = await identityFingerprint()
})
</script>

<template>
  <section class="settings">
    <aside class="side" aria-label="设置分组">
      <button class="side-back" type="button" @click="emit('back')">
        <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
          <path
            d="M9.8 3.4 5.2 8l4.6 4.6"
            fill="none"
            stroke="currentColor"
            stroke-width="1.5"
            stroke-linecap="round"
            stroke-linejoin="round"
          />
        </svg>
        返回
      </button>

      <button
        v-for="group in groups"
        :key="group.key"
        class="side-item"
        type="button"
        :class="{ active: tab === group.key }"
        :aria-current="tab === group.key ? 'page' : undefined"
        @click="tab = group.key"
      >
        {{ group.label }}
      </button>
    </aside>

    <div class="panel">
      <header class="panel-head">
        <h2>{{ activeGroup.label }}</h2>
        <p>{{ activeGroup.hint }}</p>
      </header>

      <!-- 库不可用/读取失败这类整体性问题：四个分组都受影响，所以挂在面板顶部，
           而不是塞进某一组的局部错误位（那会让人以为只有那一项坏了）。 -->
      <p v-if="settings.storageProblem" class="banner-warn" role="status">
        {{ settings.storageProblem }}
      </p>

      <div class="panel-body">
        <!-- ---------- 个人资料 ---------- -->
        <template v-if="tab === 'profile'">
          <!-- 编号放在最前面：这是用户最先想找的东西（加好友、报号），不该埋在页面底部 -->
          <div class="block">
            <p class="label">账号编号</p>
            <div class="account-row">
              <span class="account-number mono selectable">{{ auth.accountNumber || '未同步' }}</span>
              <button
                v-if="auth.accountNumber"
                class="btn"
                type="button"
                @click="copyAccountNumber"
              >
                {{ copiedNumber ? '已复制' : '复制' }}
              </button>
            </div>
            <p class="hint">
              这串编号就是你的登录名，由服务端分配、不能修改。好友搜这个号码就能找到你。
            </p>
          </div>

          <div class="block">
            <p class="label">头像</p>

            <!-- 当前头像 + 上传：先让人看到「现在是什么样」，再决定换不换 -->
            <div class="avatar-current">
              <AvatarBadge :avatar="avatar" :name="nickname || '?'" :size="64" />
              <div class="avatar-current-side">
                <button class="btn" type="button" :disabled="processingPhoto" @click="pickPhoto">
                  {{ processingPhoto ? '处理中…' : '上传照片' }}
                </button>
                <p class="hint">jpg / png / webp，自动居中裁成正方形</p>
                <p v-if="photoError" class="hint bad" role="alert">{{ photoError }}</p>
              </div>
              <input
                ref="fileInput"
                class="file-input"
                type="file"
                accept="image/jpeg,image/png,image/webp"
                @change="onPhotoPicked"
              />
            </div>

            <p class="label sub">内置头像</p>
            <div class="avatar-grid">
              <button
                v-for="id in AVATAR_IDS"
                :key="id"
                class="avatar-pick"
                type="button"
                :class="{ picked: avatar === id }"
                :title="`头像 ${id}`"
                @click="avatar = id"
              >
                <AvatarBadge :avatar="id" :name="nickname || '?'" :size="38" />
              </button>
            </div>
            <p class="hint">点色块换回内置头像；上传的照片会直接替换当前头像，保存后好友可见。</p>
          </div>

          <div class="block">
            <label class="label" for="profile-nickname">昵称</label>
            <input
              id="profile-nickname"
              v-model="nickname"
              class="field"
              type="text"
              maxlength="48"
              autocomplete="off"
              spellcheck="false"
            />
            <p class="hint" :class="{ bad: nicknameInvalid }">
              <template v-if="nicknameInvalid">昵称需为 1–24 个字符</template>
              <template v-else>{{ nicknameLength }} / 24</template>
            </p>
          </div>

          <div class="block">
            <label class="label" for="profile-signature">签名</label>
            <textarea
              id="profile-signature"
              v-model="signature"
              class="field field-area"
              rows="3"
              maxlength="120"
              placeholder="一句话介绍自己（可留空）"
            />
            <p class="hint" :class="{ bad: signatureInvalid }">
              {{ signatureLength }} / 60
            </p>
          </div>

          <div class="actions">
            <button
              class="btn primary"
              type="button"
              :disabled="!canSaveProfile"
              @click="saveProfile"
            >
              {{ savingProfile ? '保存中…' : '保存资料' }}
            </button>

            <span v-if="savedFlash" class="flash">已保存</span>
            <span v-if="profileError" class="error">{{ profileError }}</span>
            <span v-else-if="!profileDirty && !savedFlash" class="muted">没有改动</span>
          </div>
        </template>

        <!-- ---------- 账号安全 ---------- -->
        <template v-else-if="tab === 'security'">
          <div class="block">
            <label class="label" for="pw-old">当前密码</label>
            <input
              id="pw-old"
              v-model="oldPassword"
              class="field"
              type="password"
              autocomplete="current-password"
            />
          </div>

          <div class="block">
            <label class="label" for="pw-new">新密码</label>
            <input
              id="pw-new"
              v-model="newPassword"
              class="field"
              type="password"
              autocomplete="new-password"
            />
            <p class="hint" :class="{ bad: newPasswordTooShort }">
              <template v-if="newPasswordTooShort">新密码至少 8 位</template>
              <template v-else>至少 8 位</template>
            </p>
          </div>

          <div class="block">
            <label class="label" for="pw-confirm">确认新密码</label>
            <input
              id="pw-confirm"
              v-model="confirmPassword"
              class="field"
              type="password"
              autocomplete="new-password"
            />
            <p v-if="confirmMismatch" class="hint bad">两次输入不一致</p>
          </div>

          <div class="actions">
            <button
              class="btn primary"
              type="button"
              :disabled="!canChangePassword"
              @click="submitPassword"
            >
              {{ changingPassword ? '修改中…' : '修改密码' }}
            </button>
            <span v-if="passwordError" class="error">{{ passwordError }}</span>
          </div>

          <p class="hint">
            改完会用新密码重新登录：服务端会立即作废当前登录凭据，
            这样即使旧密码已经泄露，对方手上那次登录也会被踢掉。
          </p>
        </template>

        <!-- ---------- 外观 ---------- -->
        <template v-else-if="tab === 'appearance'">
          <div class="block">
            <p class="label">主题</p>
            <div class="choice-row">
              <button
                class="choice theme-choice dark"
                type="button"
                :class="{ picked: settings.theme === 'dark' }"
                @click="applyTheme('dark')"
              >
                <span class="swatch" aria-hidden="true">
                  <span class="swatch-bar" />
                  <span class="swatch-bar short" />
                </span>
                深色
              </button>

              <button
                class="choice theme-choice light"
                type="button"
                :class="{ picked: settings.theme === 'light' }"
                @click="applyTheme('light')"
              >
                <span class="swatch" aria-hidden="true">
                  <span class="swatch-bar" />
                  <span class="swatch-bar short" />
                </span>
                浅色
              </button>
            </div>
            <p class="hint">切换即时生效，不需要保存。</p>
          </div>

          <div class="block">
            <div class="label-row">
              <label class="label" for="font-size">字号</label>
              <span class="value">{{ fontSize }} px</span>
            </div>
            <input
              id="font-size"
              class="slider"
              type="range"
              min="12"
              max="20"
              step="1"
              :value="fontSize"
              @input="previewFontSize"
              @change="commitFontSize"
            />
            <p class="preview-text">
              消息的气泡、列表与输入区都跟着这一档缩放；12 到 20 之间，13 是默认值。
            </p>
          </div>

          <div class="block">
            <p class="label">聊天背景</p>
            <div class="choice-row">
              <button
                v-for="option in (['plain', 'grid', 'tint'] as const)"
                :key="option"
                class="choice wallpaper-choice"
                type="button"
                :class="[option, { picked: settings.current?.wallpaper === option }]"
                @click="applyWallpaper(option)"
              >
                {{ option === 'plain' ? '纯色' : option === 'grid' ? '细网格' : '柔和渐变' }}
              </button>
            </div>
            <p class="hint">只作用在聊天区，不影响侧栏与列表的对比度。</p>
          </div>

          <p v-if="settingsError" class="error block-error">{{ settingsError }}</p>
        </template>

        <!-- ---------- 消息 ---------- -->
        <template v-else-if="tab === 'message'">
          <div class="block">
            <div class="label-row">
              <span class="label">新消息提示音</span>
              <button
                class="switch"
                type="button"
                role="switch"
                :aria-checked="settings.current?.soundOn ?? true"
                :class="{ on: settings.current?.soundOn ?? true }"
                @click="toggleSound"
              >
                <span class="knob" />
              </button>
            </div>
            <p class="hint">
              收到消息时播放一段约 120 ms 的双音。关闭后不合成、不占用音频设备。
            </p>
          </div>

          <div class="block">
            <p class="label">发送键</p>
            <div class="choice-row">
              <button
                class="choice key-choice"
                type="button"
                :class="{ picked: (settings.current?.sendKey ?? 'Enter') === 'Enter' }"
                @click="applySendKey('Enter')"
              >
                <span class="key">Enter</span> 发送
              </button>
              <button
                class="choice key-choice"
                type="button"
                :class="{ picked: settings.current?.sendKey === 'Ctrl+Enter' }"
                @click="applySendKey('Ctrl+Enter')"
              >
                <span class="key">Ctrl + Enter</span> 发送
              </button>
            </div>
            <p class="hint">中文输入法组词时按 Enter 始终是选词，不会被当成发送。</p>
          </div>

          <div class="block">
            <p class="label">聊天记录</p>
            <p class="hint">
              清空本机全部消息与会话列表。好友、账号、设置，以及已经存到磁盘上的文件都不动。
            </p>
            <div class="actions">
              <button
                class="btn"
                :class="{ danger: clearArmed }"
                type="button"
                :disabled="clearingAll"
                @click="onClearAll"
              >
                {{ clearingAll ? '清空中…' : clearArmed ? '确认清空全部' : '清空全部聊天记录' }}
              </button>
              <span v-if="clearDone" class="flash">已清空</span>
              <span v-if="clearError" class="error">{{ clearError }}</span>
            </div>
          </div>

          <p v-if="settingsError" class="error block-error">{{ settingsError }}</p>
        </template>

        <!-- ---------- 关于 ---------- -->
        <template v-else>
          <div class="block">
            <div class="about-head">
              <span class="about-mark">
                <img :src="logoUrl" alt="" />
              </span>
              <div>
                <p class="about-name">Cheers</p>
                <p class="hint">版本 {{ version || '读取中…' }}</p>
              </div>
            </div>
            <p class="body-text">
              消息与文件在客户端之间直连传输，服务端只做账号、好友与端点发现——
              聊天正文不经过服务端，也不落服务端数据库。
            </p>
          </div>

          <div class="block">
            <div class="label-row">
              <span class="label">本机证书指纹</span>
              <span v-if="fingerprintShort" class="value mono">{{ fingerprintShort }}</span>
            </div>
            <p v-if="fingerprintGrouped" class="fingerprint mono selectable">{{ fingerprintGrouped }}</p>
            <p v-else class="hint">读取中…</p>
            <div class="actions">
              <button class="btn" type="button" :disabled="!fingerprint" @click="copyFingerprint">
                {{ fingerprintCopied ? '已复制' : '复制完整指纹' }}
              </button>
              <span class="muted">与服务端日志里的指纹逐位比对；前 8 位用于快速核对。</span>
            </div>
          </div>
        </template>
      </div>
    </div>
  </section>
</template>

<style scoped>
.settings {
  grid-column: 2 / -1;
  display: grid;
  grid-template-columns: 168px 1fr;
  min-height: 0;
  min-width: 0;
  background: var(--bg);
}

/* ---------- 左侧分组 ---------- */

.side {
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: var(--sp-3) var(--sp-2);
  background: var(--panel);
  border-right: 1px solid var(--border);
}

.side-back {
  display: flex;
  align-items: center;
  gap: var(--sp-1);
  height: 30px;
  margin-bottom: var(--sp-2);
  padding: 0 var(--sp-2);
  border-radius: var(--r-sm);
  color: var(--text-dim);
  font-size: var(--fs-sm);
  transition:
    color var(--dur-fast) var(--ease),
    background var(--dur-fast) var(--ease);
}

.side-back:hover {
  color: var(--text);
  background: var(--panel-hover);
}

.side-item {
  height: 34px;
  padding: 0 var(--sp-3);
  border-radius: var(--r-sm);
  text-align: left;
  font-size: var(--fs-md);
  color: var(--text-dim);
  transition:
    color var(--dur-fast) var(--ease),
    background var(--dur-fast) var(--ease);
}

.side-item:hover {
  color: var(--text);
  background: var(--panel-hover);
}

.side-item.active {
  color: var(--accent);
  background: var(--accent-soft);
}

/* ---------- 右侧面板 ---------- */

.panel {
  display: flex;
  flex-direction: column;
  min-width: 0;
  overflow: hidden;
}

.panel-head {
  flex: none;
  padding: var(--sp-4) var(--sp-6) var(--sp-3);
  border-bottom: 1px solid var(--border);
}

.panel-head h2 {
  font-size: var(--fs-lg);
  font-weight: 600;
}

.panel-head p {
  margin-top: 2px;
  font-size: var(--fs-sm);
  color: var(--text-faint);
}

.banner-warn {
  flex: none;
  margin: var(--sp-3) var(--sp-6) 0;
  padding: var(--sp-2) var(--sp-3);
  border-radius: var(--r-sm);
  background: var(--danger-soft);
  color: var(--danger);
  font-size: var(--fs-xs);
  line-height: 1.6;
}

.panel-body {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: var(--sp-4) var(--sp-6) var(--sp-7);
  max-width: 620px;
}

.block {
  padding: var(--sp-3) 0 var(--sp-4);
  border-bottom: 1px solid var(--border);
}

.block:last-of-type {
  border-bottom: none;
}

.label {
  display: block;
  margin-bottom: var(--sp-2);
  font-size: var(--fs-sm);
  font-weight: 600;
  color: var(--text);
}

.label-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--sp-2);
  margin-bottom: var(--sp-2);
}

.label-row .label {
  margin-bottom: 0;
}

.account-row {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
}

.account-number {
  font-size: var(--fs-lg);
  font-weight: 600;
  letter-spacing: 0.08em;
}

.value {
  font-size: var(--fs-sm);
  color: var(--text-dim);
  font-variant-numeric: tabular-nums;
}

.mono {
  font-family: 'Cascadia Mono', 'Consolas', ui-monospace, monospace;
}

.hint {
  margin-top: var(--sp-1);
  font-size: var(--fs-xs);
  color: var(--text-faint);
  line-height: 1.6;
}

.hint.bad {
  color: var(--danger);
}

.body-text {
  margin-top: var(--sp-2);
  font-size: var(--fs-sm);
  line-height: 1.8;
  color: var(--text-dim);
}

/* ---------- 表单控件 ---------- */

.field {
  width: 100%;
  height: 34px;
  padding: 0 var(--sp-3);
  border-radius: var(--r-sm);
  background: var(--panel);
  border: 1px solid var(--border);
  color: var(--text);
  font-size: var(--fs-md);
  transition: border-color var(--dur-fast) var(--ease);
}

.field:focus {
  border-color: var(--border-strong);
}

.field-area {
  height: auto;
  padding: var(--sp-2) var(--sp-3);
  line-height: 1.6;
  resize: vertical;
  min-height: 68px;
  font-family: inherit;
}

.field::placeholder {
  color: var(--text-faint);
}

.slider {
  width: 100%;
  height: 20px;
  accent-color: var(--accent);
  cursor: pointer;
}

.preview-text {
  margin-top: var(--sp-2);
  padding: var(--sp-3);
  border-radius: var(--r-sm);
  background: var(--panel);
  border: 1px solid var(--border);
  font-size: var(--fs-md);
  line-height: 1.7;
  color: var(--text);
}

/* ---------- 头像选择 ---------- */

.avatar-grid {
  display: grid;
  grid-template-columns: repeat(6, 46px);
  gap: var(--sp-2);
}

/* ---------- 当前头像 + 上传 ----------
   照片入口放在色块上方：色块是「换个样式」，照片是「换成我自己」，
   后者更需要被先看到。 */
.avatar-current {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  margin-bottom: var(--sp-4);
}

.avatar-current-side {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.avatar-current-side .hint {
  margin-top: 0;
}

/* 用 CSS 隐藏而不是 hidden 属性：某些 WebView 版本对 hidden 的 input
   仍然会把焦点留在不可见元素上，键盘 Tab 会"跳进"一个看不见的控件。 */
.file-input {
  display: none;
}

.label.sub {
  margin-bottom: var(--sp-2);
  font-size: var(--fs-xs);
  font-weight: 500;
  color: var(--text-dim);
}

.avatar-pick {
  display: grid;
  place-items: center;
  width: 46px;
  height: 46px;
  border-radius: var(--r-sm);
  border: 1px solid transparent;
  transition:
    border-color var(--dur-fast) var(--ease),
    background var(--dur-fast) var(--ease);
}

.avatar-pick:hover {
  background: var(--panel-hover);
}

.avatar-pick.picked {
  border-color: var(--accent);
  background: var(--accent-soft);
}

/* ---------- 选项卡 ---------- */

.choice-row {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sp-2);
}

.choice {
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: var(--sp-1);
  min-width: 116px;
  padding: var(--sp-2) var(--sp-3);
  border-radius: var(--r-md);
  border: 1px solid var(--border);
  background: var(--panel);
  color: var(--text-dim);
  font-size: var(--fs-sm);
  transition:
    border-color var(--dur-fast) var(--ease),
    background var(--dur-fast) var(--ease),
    color var(--dur-fast) var(--ease);
}

.choice:hover {
  border-color: var(--border-strong);
  color: var(--text);
}

.choice.picked {
  border-color: var(--accent);
  background: var(--accent-soft);
  color: var(--text);
}

/* 主题预览块：用固定色而不是 token —— 它要展示的就是"那个主题长什么样"，
   跟着当前主题变的话，选浅色时两块会变成一样。 */
.swatch {
  display: flex;
  flex-direction: column;
  gap: 4px;
  justify-content: center;
  width: 100%;
  height: 44px;
  padding: 0 8px;
  border-radius: 8px;
  border: 1px solid var(--swatch-dark-border);
}

.theme-choice.dark .swatch {
  background: var(--swatch-dark-bg);
}

.theme-choice.light .swatch {
  background: var(--swatch-light-bg);
  border-color: var(--swatch-light-border);
}

.swatch-bar {
  height: 6px;
  width: 62%;
  border-radius: 99px;
  background: var(--swatch-accent);
}

.swatch-bar.short {
  width: 38%;
  background: var(--swatch-dim);
}

.theme-choice.light .swatch-bar.short {
  background: var(--swatch-light-dim);
}

/* 背景预览：色块直接用最终效果的近似（内联渐变，不依赖当前界面背景） */
.wallpaper-choice::before {
  content: '';
  display: block;
  width: 100%;
  height: 34px;
  border-radius: 8px;
  border: 1px solid var(--border);
}

.wallpaper-choice.plain::before {
  background: var(--bg);
}

.wallpaper-choice.grid::before {
  background-color: var(--bg);
  background-image:
    linear-gradient(to right, var(--grid-line) 1px, transparent 1px),
    linear-gradient(to bottom, var(--grid-line) 1px, transparent 1px);
  background-size: 10px 10px;
}

.wallpaper-choice.tint::before {
  background:
    radial-gradient(120px 60px at 20% 0%, var(--accent-soft), transparent 70%),
    radial-gradient(120px 60px at 90% 100%, var(--accent-soft), transparent 72%),
    var(--bg);
}

.key-choice {
  flex-direction: row;
  align-items: center;
  gap: var(--sp-2);
}

.key {
  padding: 1px 6px;
  border-radius: 6px;
  border: 1px solid var(--border-strong);
  background: var(--bg-elevated);
  font-size: var(--fs-xs);
  color: var(--text);
  font-family: 'Cascadia Mono', 'Consolas', ui-monospace, monospace;
}

/* ---------- 开关 ---------- */

.switch {
  position: relative;
  width: 40px;
  height: 22px;
  flex: none;
  border-radius: var(--r-full);
  background: var(--panel-active);
  border: 1px solid var(--border);
  transition: background var(--dur-base) var(--ease);
}

.switch.on {
  background: var(--accent);
  border-color: var(--accent);
}

.knob {
  position: absolute;
  top: 2px;
  left: 2px;
  width: 16px;
  height: 16px;
  border-radius: var(--r-full);
  background: var(--text-dim);
  transition:
    transform var(--dur-base) var(--ease),
    background var(--dur-base) var(--ease);
}

.switch.on .knob {
  transform: translateX(18px);
  background: var(--on-accent);
}

/* ---------- 动作区 ---------- */

.actions {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
  margin-top: var(--sp-3);
  flex-wrap: wrap;
}

.btn {
  height: 32px;
  padding: 0 var(--sp-4);
  border-radius: var(--r-sm);
  border: 1px solid var(--border-strong);
  background: var(--panel);
  color: var(--text);
  font-size: var(--fs-sm);
  transition:
    background var(--dur-fast) var(--ease),
    border-color var(--dur-fast) var(--ease);
}

.btn:hover:not(:disabled) {
  background: var(--panel-hover);
}

.btn.danger {
  border-color: transparent;
  background: var(--danger);
  color: var(--on-accent);
}

.btn.danger:hover:not(:disabled) {
  background: var(--danger-active);
}

.btn.primary {
  border-color: var(--accent);
  background: var(--accent);
  color: var(--on-accent);
}

.btn.primary:hover:not(:disabled) {
  background: var(--accent-hover);
  border-color: var(--accent-hover);
}

.muted {
  font-size: var(--fs-xs);
  color: var(--text-faint);
}

.error {
  font-size: var(--fs-xs);
  color: var(--danger);
  line-height: 1.6;
}

.block-error {
  margin-top: var(--sp-2);
}

.flash {
  font-size: var(--fs-xs);
  color: var(--ok);
  animation: flash-in var(--dur-base) var(--ease);
}

@keyframes flash-in {
  from {
    opacity: 0;
    transform: translateY(2px);
  }
  to {
    opacity: 1;
    transform: none;
  }
}

/* ---------- 关于 ---------- */

.about-head {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
}

.about-mark {
  display: grid;
  place-items: center;
  width: 38px;
  height: 38px;
}

.about-mark img {
  width: 100%;
  height: 100%;
  display: block;
  object-fit: contain;
}

.about-name {
  font-size: var(--fs-lg);
  font-weight: 600;
}

.fingerprint {
  margin-top: var(--sp-2);
  padding: var(--sp-3);
  border-radius: var(--r-sm);
  background: var(--panel);
  border: 1px solid var(--border);
  font-size: var(--fs-sm);
  line-height: 1.9;
  letter-spacing: 0.04em;
  color: var(--text-dim);
  word-break: break-all;
}

/* 窄窗口：左栏收窄，头像网格降到 4 列 */
@media (max-width: 980px) {
  .settings {
    grid-template-columns: 140px 1fr;
  }

  .avatar-grid {
    grid-template-columns: repeat(4, 46px);
  }
}
</style>
