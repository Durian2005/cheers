<script setup lang="ts">
/**
 * 闪照气泡（T4.9）：未查看 / 揭开中 / 已焚毁 / 解密失败 四态。
 *
 * 四条容易做错的，都在这里定死：
 * - **点击不揭开**：文字要拖动 ≥ 8 px 才揭开（FR-B3）。误触就烧掉一条消息，
 *   用户会认为功能有 bug。
 * - **DOM 里不能有明文**：未查看时铺等长 `█` 块，长度来自 `enc.len`；
 *   明文只在揭开时从 burn store 取，倒计时结束立刻清空。
 * - **组件卸载必须焚毁**：用户切走会话就把明文留在内存里，是最容易漏的一条。
 * - **失败不重试**：解密失败 = 密文坏了，重试也是坏的，所以不给按钮。
 *
 * 依赖 store：burn（揭开态与倒计时）。
 */
import { computed, onMounted, onUnmounted, ref } from 'vue'
import { acceptFile, rejectFile, type StoredMessage } from '../api/tauri'
import { useBurnStore } from '../stores/burn'

const props = defineProps<{ message: StoredMessage }>()

const burn = useBurnStore()

/** 拖动判定阈值（px）。小于它算点击，不揭开。 */
const DRAG_THRESHOLD = 8
/** 图片长按进入查看的时长（ms）。 */
const LONG_PRESS_MS = 300

const isOut = computed(() => props.message.direction === 'out')
const isImage = computed(() => props.message.msgType === 'image')

/** 已焚毁：`burnedAt` 有值（后端写库）或状态是 `burned`。 */
const burned = computed(
  () => props.message.burnMeta?.burnedAt != null || props.message.status === 'burned',
)

/** 正在揭开这条。 */
const revealing = computed(() => burn.isRevealing(props.message.msgId))

/** 揭开失败（且还没被焚毁）。 */
const failed = computed(
  () =>
    !burned.value &&
    burn.failure?.msgId === props.message.msgId &&
    (burn.failure.code === 'decrypt_failed' || burn.failure.code === 'missing_key'),
)

/** 发送方：发出即焚，只留占位。 */
const sentPlaceholder = computed(() => isOut.value && !revealing.value)

/**
 * 图片闪照的传输阶段（文字闪照没有 `fileMeta`，恒为 `null`）。
 *
 * T4.11 三端验收撞出来的真问题：图片闪照的接收方原来直接看到
 * 「长按查看，松手即焚」，但此刻文件根本没传过来 —— 因为 OFFER 之后
 * 需要接收方点「接收」，而闪照气泡当时**没有这个按钮**。表现是长按无反应，
 * 几百 KB 的图看着像坏了。文字闪照没有这一步（帧里直接带内容），所以此前没暴露。
 */
const transferState = computed(() => props.message.fileMeta?.state ?? null)

/** 收到了 OFFER 还没表态。 */
const awaitingAccept = computed(
  () => isImage.value && !isOut.value && transferState.value === 'offered',
)

/** 正在接收：还不能看，但也不该让人长按。 */
const receiving = computed(() => isImage.value && transferState.value === 'transferring')

/** 图片闪照的终态异常：说清发生了什么，而不是显示一个点不动的遮罩。 */
const transferNote = computed(() => {
  if (!isImage.value || isOut.value) return null
  switch (transferState.value) {
    case 'rejected':
      return '已拒绝'
    case 'canceled':
      return '已取消'
    case 'failed':
      return '接收失败'
    default:
      return null
  }
})

/** 无手势可用：没接收 / 接收中 / 已失败，长按都没有意义。 */
const inert = computed(
  () => awaitingAccept.value || receiving.value || transferNote.value !== null,
)

/** 接收/拒绝按钮的防连点。 */
const acting = ref(false)

async function onAccept(): Promise<void> {
  const fileId = props.message.fileMeta?.fileId
  if (!fileId || acting.value) return
  acting.value = true
  await acceptFile(props.message.convId, fileId)
  acting.value = false
}

async function onReject(): Promise<void> {
  const fileId = props.message.fileMeta?.fileId
  if (!fileId || acting.value) return
  acting.value = true
  await rejectFile(props.message.convId, fileId)
  acting.value = false
}

/**
 * 文字遮罩：按**明文字符数**铺等长 `█`（protocol §8.2 的口径）。
 *
 * 长度存在 `enc.len` 里，因为 `content` 必须为空——没有别处能拿到这个数。
 * 上限 200：4000 字的消息铺 4000 个块会把气泡撑成一堵墙，
 * 而遮罩只需要表达"这里有一大段内容"，不必真的画满。
 */
const maskBlocks = computed(() => {
  // 只对文字闪照铺块；图片用占位卡片。
  if (isImage.value) return ''
  const len = Math.max(1, Math.min(props.message.burnMeta?.enc?.len ?? 24, 200))
  return '█'.repeat(len)
})

/** 图片占位卡片上的尺寸说明。 */
const sizeText = computed(() => {
  const size = props.message.fileMeta?.size ?? 0
  if (size <= 0) return ''
  if (size < 1024) return `${size} B`
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(0)} KB`
  return `${(size / 1024 / 1024).toFixed(1)} MB`
})

// ---------------------------------------------------------------------------
// 手势：文字拖动揭开，图片长按揭开
// ---------------------------------------------------------------------------

/** 文字：按下时的位置。`null` = 没在按。 */
let startPoint: { x: number; y: number } | null = null
/** 图片：长按定时器。 */
let pressTimer: ReturnType<typeof setTimeout> | null = null
/** 图片：是否已因长按进入揭开（松手时据此焚毁）。 */
const pressing = ref(false)

function cancelPress(): void {
  if (pressTimer !== null) {
    clearTimeout(pressTimer)
    pressTimer = null
  }
}

function onPointerDown(event: PointerEvent): void {
  // 已焚毁 / 已损坏 / 发送方占位 / 还没接收：不接受任何手势。
  if (burned.value || failed.value || sentPlaceholder.value || inert.value) return
  if (event.button !== 0) return

  if (isImage.value) {
    pressing.value = true
    cancelPress()
    pressTimer = setTimeout(() => {
      pressTimer = null
      void burn.reveal(props.message.msgId, 'image')
    }, LONG_PRESS_MS)
    return
  }

  startPoint = { x: event.clientX, y: event.clientY }
}

function onPointerMove(event: PointerEvent): void {
  if (isImage.value && pressing.value) {
    // 移动超过阈值视为滚动/误触：取消长按（否则上下翻聊天就会点开闪照）。
    if (startPoint && distance(event) > DRAG_THRESHOLD) {
      cancelPress()
      pressing.value = false
      startPoint = null
    }
    return
  }

  if (!startPoint || revealing.value) return

  if (distance(event) >= DRAG_THRESHOLD) {
    startPoint = null
    void burn.reveal(props.message.msgId, 'text')
  }
}

function distance(event: PointerEvent): number {
  if (!startPoint) return 0
  return Math.hypot(event.clientX - startPoint.x, event.clientY - startPoint.y)
}

function onPointerUp(): void {
  if (isImage.value) {
    cancelPress()
    // 松手即焚（FR-B5）：按住看完就松手，不留第二次机会。
    if (pressing.value && burn.isRevealing(props.message.msgId)) {
      void burn.burn(props.message.msgId)
    }
    pressing.value = false
    startPoint = null
    return
  }

  startPoint = null
}

/**
 * 指针在元素外松开时也要收尾。
 *
 * 只在元素上监听 `pointerup` 的话，按住后拖出气泡再松手，长按定时器会继续跑，
 * 300 ms 后图就自己揭开了——用户以为自己取消了。
 */
function onWindowPointerUp(): void {
  onPointerUp()
}

// 图片长按的位移判定也需要起点：统一在按下时记录，两个分支共用。
function handleDown(event: PointerEvent): void {
  startPoint = { x: event.clientX, y: event.clientY }
  onPointerDown(event)
}

onMounted(() => {
  window.addEventListener('pointerup', onWindowPointerUp)
})

onUnmounted(() => {
  window.removeEventListener('pointerup', onWindowPointerUp)
  cancelPress()
  // 卸载时还在揭开 → 立即焚毁（切会话、关窗口都走这里）。
  if (burn.isRevealing(props.message.msgId)) {
    void burn.burn(props.message.msgId)
  }
})
</script>

<template>
  <span
    class="burn"
    :class="{
      out: isOut,
      burned,
      failed,
      revealing,
      interactive: !burned && !failed && !sentPlaceholder && !inert,
      awaiting: awaitingAccept,
    }"
    @pointerdown="handleDown"
    @pointermove="onPointerMove"
  >
    <!-- 揭开中：明文 / 图片 + 倒计时角标 -->
    <template v-if="revealing">
      <span class="countdown" aria-live="polite">{{ burn.remaining }}s</span>
      <span v-if="burn.text !== null" class="plain selectable">{{ burn.text }}</span>
      <img v-else-if="burn.imageUrl" class="revealed-image" :src="burn.imageUrl" alt="闪照" />
    </template>

    <!-- 已焚毁 -->
    <span v-else-if="burned" class="state-line">
      <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true">
        <path
          d="M3.4 4.6h9.2l-1 8.2a1.4 1.4 0 0 1-1.4 1.2H5.8a1.4 1.4 0 0 1-1.4-1.2Z"
          fill="none"
          stroke="currentColor"
          stroke-width="1.2"
          stroke-linejoin="round"
        />
        <path d="M6.2 4.6V3.4a1.8 1.8 0 0 1 3.6 0v1.2" fill="none" stroke="currentColor" stroke-width="1.2" />
      </svg>
      消息已销毁
    </span>

    <!-- 解密失败 -->
    <span v-else-if="failed" class="state-line">
      <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true">
        <path d="M8 2.6 14.2 13H1.8Z" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" />
        <path d="M8 6.2v3.2M8 11.2v.6" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
      </svg>
      闪照已损坏
    </span>

    <!-- 发送方：只留占位 -->
    <span v-else-if="sentPlaceholder" class="state-line muted">
      <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true">
        <path d="M2.6 8 13.4 3.2 11.5 12.6 8 9.6Z" fill="none" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" />
      </svg>
      {{ message.status === 'failed' ? '闪照发送失败' : '闪照已发送（不可查看）' }}
    </span>

    <!-- 未查看：文字遮罩 / 图片占位 -->
    <template v-else>
      <!-- 图片闪照要先接收：此刻文件还没过来，"长按查看"是句空话 -->
      <template v-if="awaitingAccept">
        <!-- 不套 `.image-veil`：那是个自带底色的占位块，套在虚线气泡里会变成"框里套框" -->
        <span class="offer-line">
          <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true">
            <rect x="3" y="5" width="18" height="14" rx="2.6" fill="none" stroke="currentColor" stroke-width="1.3" />
            <circle cx="8.6" cy="10" r="1.5" fill="currentColor" />
            <path d="M4.4 17.2 9.6 12l3.2 3.2 2.6-2.4 4.2 4.4" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" />
          </svg>
          <!-- 不给文件名：闪照的意义之一就是"对方发来什么"本身也不该提前泄露 -->
          <span class="veil-caption">对方发来一张闪照{{ sizeText ? ` · ${sizeText}` : '' }}</span>
        </span>

        <span class="actions">
          <button class="btn primary" type="button" :disabled="acting" @click="onAccept">接收</button>
          <button class="btn" type="button" :disabled="acting" @click="onReject">拒绝</button>
        </span>
      </template>

      <!-- 终态异常：拒绝 / 取消 / 失败 -->
      <span v-else-if="transferNote" class="state-line">{{ transferNote }}</span>

      <template v-else>
        <span v-if="isImage" class="image-veil">
          <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true">
            <rect x="3" y="5" width="18" height="14" rx="2.6" fill="none" stroke="currentColor" stroke-width="1.3" />
            <circle cx="8.6" cy="10" r="1.5" fill="currentColor" />
            <path d="M4.4 17.2 9.6 12l3.2 3.2 2.6-2.4 4.2 4.4" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" />
          </svg>
          <span class="veil-caption">闪照{{ sizeText ? ` · ${sizeText}` : '' }}</span>
        </span>

        <span v-else class="mask" aria-hidden="true">{{ maskBlocks }}</span>

        <span class="hint">
          {{ receiving ? '接收中…' : isImage ? '长按查看，松手即焚' : '按住拖动查看，看后即焚' }}
        </span>
      </template>
    </template>
  </span>
</template>

<style scoped>
.burn {
  position: relative;
  display: inline-flex;
  flex-direction: column;
  gap: var(--sp-1);
  max-width: min(560px, 68%);
  /* 销毁/损坏态的文案很短，不给最小宽度会被挤成两行竖条 —— 看起来像布局坏了 */
  min-width: 132px;
  padding: var(--sp-2) var(--sp-3);
  border-radius: var(--r-lg);
  font-size: var(--fs-md);
  line-height: 1.65;
  user-select: none;
  -webkit-user-select: none;
}

/* 待表态：和"未查看"同一套虚线边框，但**不**给 grab 光标 ——
   这里能点的是下面的按钮，气泡本身拖不动，给了抓手就等于骗用户去试试。 */
.burn.awaiting {
  border: 1px dashed var(--border-strong);
  background: var(--panel);
  /* 文案 + 两个按钮同一行放得下，气泡才不会挤成细长条 */
  min-width: 188px;
}

/* 未查看的视觉：主色虚线边框，一眼看出"这里点得动但还没点" */
.burn.interactive {
  border: 1px dashed var(--border-strong);
  background: var(--panel);
  cursor: grab;
  touch-action: none;
}

.burn.interactive:active {
  cursor: grabbing;
}

.burn.out.interactive {
  border-color: var(--accent);
  background: var(--accent-soft);
}

.burn.revealing {
  /* 揭开时用实线边框：状态从"待查看"变成了"正在看" */
  border: 1px solid var(--accent);
  background: var(--panel);
  color: var(--text);
  cursor: default;
}

.burn.burned,
.burn.failed {
  border: 1px solid var(--border);
  background: var(--bg-elevated);
  color: var(--text-faint);
  cursor: default;
}

.burn.failed {
  color: var(--danger);
}

/* 文字遮罩：等宽字体 + 块字符，块本身没有语义（DOM 里也不含原文） */
.mask {
  font-family: 'Cascadia Mono', 'Consolas', ui-monospace, monospace;
  letter-spacing: 0.06em;
  color: var(--text-faint);
  line-height: 1.4;
  overflow: hidden;
}

.offer-line {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  color: var(--text-dim);
  /* 一句话不该在"闪照"两个字中间换行：气泡可以变宽，字不能被拆 */
  white-space: nowrap;
}

.actions {
  display: inline-flex;
  gap: var(--sp-2);
  margin-top: var(--sp-2);
}

/* 与文件卡片的按钮同一套观感：同一件事（接收/拒绝）不该在两种卡片上长得不一样 */
.btn {
  padding: 5px 12px;
  font-size: var(--fs-sm);
  color: var(--text);
  cursor: pointer;
  background: var(--panel-hover);
  border: 1px solid var(--border);
  border-radius: var(--r-full);
  transition:
    background var(--dur-fast) var(--ease),
    border-color var(--dur-fast) var(--ease);
}

.btn:hover:not(:disabled) {
  background: var(--panel-active);
  border-color: var(--border-strong);
}

.btn:disabled {
  cursor: not-allowed;
  color: var(--text-faint);
}

.btn.primary {
  background: var(--accent-soft);
  border-color: transparent;
  color: var(--accent);
}

.btn.primary:hover:not(:disabled) {
  background: var(--accent);
  color: var(--on-accent);
}

.hint {
  font-size: var(--fs-xs);
  color: var(--text-faint);
}

.burn.out .hint {
  color: var(--accent);
}

/* 图片占位：不暴露任何像素信息，只给尺寸 */
.image-veil {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  min-width: 168px;
  padding: var(--sp-3) var(--sp-4);
  border-radius: var(--r-sm);
  background: var(--panel-active);
  color: var(--text-dim);
}

.veil-caption {
  font-size: var(--fs-sm);
}

.revealed-image {
  display: block;
  max-width: min(420px, 52vw);
  max-height: 360px;
  border-radius: var(--r-sm);
  object-fit: contain;
}

.plain {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

/* 倒计时角标：右上角，压在边框上 */
.countdown {
  position: absolute;
  top: -9px;
  right: -6px;
  min-width: 30px;
  padding: 0 6px;
  height: 18px;
  display: grid;
  place-items: center;
  border-radius: var(--r-full);
  background: var(--accent);
  color: var(--on-accent);
  font-size: 11px;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
  line-height: 1;
}

.state-line {
  display: inline-flex;
  align-items: center;
  gap: var(--sp-1);
  font-size: var(--fs-sm);
  color: inherit;
  /* 图标 + 四个字必须在一行：换行后气泡会退化成一条窄柱 */
  white-space: nowrap;
  padding: 2px 0;
}

.state-line.muted {
  color: var(--text-faint);
}
</style>
