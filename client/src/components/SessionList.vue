<script setup lang="ts">
/**
 * 会话列表栏。
 *
 * M0 阶段没有登录与好友数据，所以这里展示真实空状态，而不是塞假会话：
 * 占位数据一旦混进来，后面很难分辨哪些是界面骨架、哪些是没接上的功能。
 * 搜索框先禁用并标注来源，等 T0.8 之后再接真实过滤。
 */
</script>

<template>
  <aside class="sessions">
    <div class="head">
      <h2>消息</h2>
      <button class="compose" type="button" aria-label="发起会话" title="发起会话（M2 起可用）" disabled>
        <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true">
          <path d="M8 3.5v9M3.5 8h9" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
        </svg>
      </button>
    </div>

    <label class="search">
      <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
        <circle cx="7" cy="7" r="4.2" fill="none" stroke="currentColor" stroke-width="1.3" />
        <path d="M10.2 10.2 13.4 13.4" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
      </svg>
      <input type="text" placeholder="搜索会话" disabled />
    </label>

    <div class="empty">
      <div class="empty-art" aria-hidden="true">
        <svg viewBox="0 0 64 64" width="64" height="64">
          <rect
            x="9.5"
            y="14.5"
            width="45"
            height="29"
            rx="8"
            fill="none"
            stroke="currentColor"
            stroke-width="1.4"
            stroke-dasharray="4 4"
          />
          <path
            d="M24 31h16M24 25h10"
            stroke="currentColor"
            stroke-width="1.6"
            stroke-linecap="round"
            opacity="0.7"
          />
          <circle cx="43" cy="25" r="2" fill="currentColor" opacity="0.5" />
        </svg>
      </div>
      <p class="empty-title">还没有会话</p>
      <p class="empty-hint">登录并添加好友后，对话会出现在这里</p>
    </div>
  </aside>
</template>

<style scoped>
.sessions {
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: var(--panel);
  border-right: 1px solid var(--border);
}

.head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: var(--sp-4) var(--sp-4) var(--sp-2);
}

.head h2 {
  font-size: var(--fs-lg);
  font-weight: 600;
}

.compose {
  display: grid;
  place-items: center;
  width: 28px;
  height: 28px;
  border-radius: var(--r-sm);
  color: var(--text-dim);
  border: 1px solid var(--border);
  transition:
    background var(--dur-fast) var(--ease),
    color var(--dur-fast) var(--ease);
}

.compose:not(:disabled):hover {
  background: var(--panel-hover);
  color: var(--text);
}

.search {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  margin: 0 var(--sp-3) var(--sp-2);
  padding: 0 var(--sp-3);
  height: 32px;
  border-radius: var(--r-sm);
  background: var(--bg-elevated);
  border: 1px solid var(--border);
  color: var(--text-faint);
}

.search input {
  width: 100%;
  background: none;
  border: none;
  font-size: var(--fs-sm);
  color: var(--text);
}

.search input::placeholder {
  color: var(--text-faint);
}

.search:focus-within {
  border-color: var(--border-strong);
}

.empty {
  display: flex;
  flex: 1;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: var(--sp-1);
  padding: 0 var(--sp-5) var(--sp-6);
  text-align: center;
  color: var(--text-faint);
}

.empty-art {
  color: var(--text-faint);
  opacity: 0.75;
  margin-bottom: var(--sp-2);
}

.empty-title {
  font-size: var(--fs-md);
  font-weight: 500;
  color: var(--text-dim);
}

.empty-hint {
  font-size: var(--fs-sm);
  line-height: 1.6;
  color: var(--text-faint);
}
</style>
