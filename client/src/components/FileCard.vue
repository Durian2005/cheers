<script setup lang="ts">
/**
 * 文件卡片（T4.4，FR-FL1–FL6）：消息流内的传输卡片。
 *
 * 职责与依赖：
 * - 只负责"一块卡片怎么画"：状态、进度、速率、按钮；
 * - 动作（接收 / 拒绝 / 取消 / 打开文件夹）直接调 `api/tauri.ts`，
 *   随后的状态变化由 `file:state` 事件驱动（`stores/file.ts` 消费）——
 *   卡片不自己改状态，否则"点完按钮的乐观更新"和"真实结果"会打架；
 * - 图片消息（`msgType === 'image'` 且已完成）内联预览，
 *   超过内联上限时后端返回 `too_large`，降级为普通文件卡片。
 *
 * 状态来源的优先级：`fileStore.transferOf(msgId)`（在途，事件驱动，最新）
 * → `message.fileMeta`（落库值，重启后唯一来源）。
 */
import { computed, onMounted, ref, watch } from 'vue'
import {
  acceptFile,
  cancelFile,
  openPath,
  readImagePreview,
  rejectFile,
  type StoredMessage,
} from '../api/tauri'
import { fileReasonText, useFileStore } from '../stores/file'

const props = defineProps<{ message: StoredMessage }>()

const fileStore = useFileStore()

const meta = computed(() => props.message.fileMeta)

/** 在途视图优先：进度事件比落库值新。 */
const view = computed(() => fileStore.transferOf(props.message.msgId))

const state = computed(() => view.value?.state ?? meta.value?.state ?? 'failed')
const transferred = computed(() => view.value?.transferred ?? meta.value?.transferred ?? 0)
const total = computed(() => view.value?.total ?? meta.value?.size ?? 0)
const bps = computed(() => view.value?.bps ?? 0)
const reason = computed(() => view.value?.reason ?? meta.value?.reason)
const localPath = computed(() => meta.value?.localPath)
const isImage = computed(() => props.message.msgType === 'image')

const percent = computed(() => {
  if (total.value <= 0) return 0
  return Math.min(100, Math.round((transferred.value / total.value) * 100))
})

const busy = computed(() => state.value === 'offered' || state.value === 'transferring')
const acting = ref(false)

/** 内联预览的 data URL。图片完成且未超限时才有值。 */
const previewUrl = ref<string | null>(null)
const previewTooLarge = ref(false)

async function loadPreview(): Promise<void> {
  previewUrl.value = null
  previewTooLarge.value = false
  if (!isImage.value || state.value !== 'done' || !localPath.value) return

  const result = await readImagePreview(localPath.value)
  if (result.ok && result.dataUrl) {
    previewUrl.value = result.dataUrl
  } else if (result.code === 'too_large') {
    previewTooLarge.value = true
  }
}

onMounted(loadPreview)
watch(() => [state.value, localPath.value], loadPreview)

async function onAccept(): Promise<void> {
  if (!meta.value || acting.value) return
  acting.value = true
  await acceptFile(props.message.convId, meta.value.fileId)
  acting.value = false
}

async function onReject(): Promise<void> {
  if (!meta.value || acting.value) return
  acting.value = true
  await rejectFile(props.message.convId, meta.value.fileId)
  acting.value = false
}

async function onCancel(): Promise<void> {
  if (!meta.value || acting.value) return
  acting.value = true
  await cancelFile(props.message.convId, meta.value.fileId)
  acting.value = false
}

async function onOpenFolder(): Promise<void> {
  if (localPath.value) await openPath(localPath.value, true)
}

async function onOpenImage(): Promise<void> {
  if (localPath.value) await openPath(localPath.value, false)
}

/** 状态文案。终态说清"发生了什么"，不给用户一个只写着"完成"的谜语。 */
const stateText = computed(() => {
  switch (state.value) {
    case 'offered':
      return props.message.direction === 'out' ? '等待对方接收' : '对方发来文件'
    case 'transferring':
      return '传输中'
    case 'done':
      return '已完成'
    case 'canceled':
      return '已取消'
    case 'rejected':
      return props.message.direction === 'out' ? '对方已拒绝' : '已拒绝'
    case 'failed':
      return reason.value ? fileReasonText(reason.value) : '传输失败'
    default:
      return ''
  }
})

/** 失败态的补充说明：原因文案本身已经说了"怎么办"，不重复。 */
const failed = computed(() => state.value === 'failed')

function humanSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`
}

function humanRate(bytesPerSecond: number): string {
  if (bytesPerSecond <= 0) return ''
  return `${humanSize(bytesPerSecond)}/s`
}
</script>

<template>
  <div class="card" :class="{ failed }" role="group" :aria-label="`文件 ${meta?.name ?? ''}`">
    <!-- 图片内联预览（FR-FL6）：只认"已完成 + 有路径 + 后端读得出"三条件齐备。 -->
    <img
      v-if="previewUrl"
      :src="previewUrl"
      class="preview"
      alt="图片预览"
      @click="onOpenImage"
    />
    <div v-else-if="isImage && state === 'done' && previewTooLarge" class="preview-fallback">
      图片过大，未内联预览
    </div>

    <div class="row">
      <div class="icon" aria-hidden="true">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6">
          <path d="M13 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V9l-6-6Z" />
          <path d="M13 3v6h6" />
        </svg>
      </div>

      <div class="info">
        <div class="name">{{ meta?.name ?? '未知文件' }}</div>
        <div class="meta">
          <span>{{ humanSize(total) }}</span>
          <span class="sep">·</span>
          <span :class="{ done: state === 'done', bad: failed || state === 'rejected' }">
            {{ stateText }}
          </span>
          <template v-if="state === 'transferring' && humanRate(bps)">
            <span class="sep">·</span>
            <span>{{ humanRate(bps) }}</span>
          </template>
        </div>
      </div>

      <div class="actions">
        <!-- 接收 / 拒绝：只出现在收到的待表态卡片上 -->
        <template v-if="state === 'offered' && props.message.direction === 'in'">
          <button class="btn primary" :disabled="acting" @click="onAccept">接收</button>
          <button class="btn" :disabled="acting" @click="onReject">拒绝</button>
        </template>

        <!-- 取消：等待表态与传输中都可点（FR-FL4） -->
        <button
          v-if="busy && props.message.direction === 'out'"
          class="btn"
          :disabled="acting"
          @click="onCancel"
        >
          取消
        </button>
        <button
          v-if="state === 'transferring' && props.message.direction === 'in'"
          class="btn"
          :disabled="acting"
          @click="onCancel"
        >
          取消
        </button>

        <!-- 打开文件夹：完成后双方都可用（FR-FL5） -->
        <button
          v-if="state === 'done' && localPath"
          class="btn"
          @click="onOpenFolder"
        >
          打开文件夹
        </button>
      </div>
    </div>

    <!-- 进度条用 transform 缩放而不是改 width：每 100ms 一次事件，改 width 会触发整页布局。 -->
    <div v-if="state === 'transferring'" class="track">
      <div
        class="fill"
        :style="{ transform: `scaleX(${percent / 100})` }"
      />
    </div>
  </div>
</template>

<style scoped>
.card {
  display: flex;
  flex-direction: column;
  gap: var(--sp-2);
  min-width: 260px;
  max-width: 360px;
  padding: var(--sp-3);
  border: 1px solid var(--border);
  border-radius: var(--r-md);
  background: var(--panel);
  transition: border-color var(--dur-fast) var(--ease);
}

.card:hover {
  border-color: var(--border-strong);
}

.card.failed {
  border-color: var(--danger);
}

.preview {
  width: 100%;
  max-height: 200px;
  object-fit: contain;
  border-radius: var(--r-sm);
  background: var(--bg);
  cursor: pointer;
}

.preview-fallback {
  padding: var(--sp-3);
  font-size: var(--fs-sm);
  color: var(--text-dim);
  text-align: center;
  background: var(--bg);
  border-radius: var(--r-sm);
}

.row {
  display: flex;
  align-items: center;
  gap: var(--sp-3);
}

.icon {
  display: flex;
  flex-shrink: 0;
  align-items: center;
  justify-content: center;
  width: 36px;
  height: 36px;
  border-radius: var(--r-sm);
  background: var(--accent-soft);
  color: var(--accent);
}

.icon svg {
  width: 20px;
  height: 20px;
}

.info {
  display: flex;
  flex: 1;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.name {
  overflow: hidden;
  font-size: var(--fs-md);
  font-weight: 500;
  color: var(--text);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.meta {
  display: flex;
  gap: var(--sp-1);
  font-size: var(--fs-xs);
  color: var(--text-dim);
}

.meta .sep {
  color: var(--text-faint);
}

.meta .done {
  color: var(--ok);
}

.meta .bad {
  color: var(--danger);
}

.actions {
  display: flex;
  flex-shrink: 0;
  gap: var(--sp-2);
}

.btn {
  padding: 5px 12px;
  font-size: var(--fs-sm);
  color: var(--text);
  cursor: pointer;
  background: var(--panel-hover);
  border: 1px solid var(--border);
  border-radius: var(--r-full);
  transition: background var(--dur-fast) var(--ease), border-color var(--dur-fast) var(--ease);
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

.track {
  height: 4px;
  overflow: hidden;
  background: var(--panel-hover);
  border-radius: var(--r-full);
}

.fill {
  width: 100%;
  height: 100%;
  background: var(--accent);
  border-radius: var(--r-full);
  transform-origin: left center;
  transition: transform 160ms var(--ease);
}
</style>
