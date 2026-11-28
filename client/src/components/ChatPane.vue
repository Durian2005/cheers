<script setup lang="ts">
/**
 * 会话区。M0 只有空状态：不伪造一段对话来"填满"界面。
 *
 * 空状态本身就是产品说明的位置——这里顺带把"两端直连、服务端不转发"
 * 讲清楚，第一次打开的人不用翻 README 也知道这个软件特殊在哪。
 */
</script>

<template>
  <section class="chat">
    <div class="stage">
      <div class="art" aria-hidden="true">
        <svg viewBox="0 0 240 120" width="240" height="120">
          <!-- 两个端节点：左边是自己，右边是好友 -->
          <rect
            x="12"
            y="38"
            width="52"
            height="44"
            rx="12"
            fill="none"
            stroke="currentColor"
            stroke-width="1.4"
          />
          <rect
            x="176"
            y="38"
            width="52"
            height="44"
            rx="12"
            fill="none"
            stroke="currentColor"
            stroke-width="1.4"
          />

          <!-- 直连链路：虚线表示"尚未建立"，实心点表示两端各持一份证书指纹 -->
          <path
            d="M70 60h100"
            stroke="currentColor"
            stroke-width="1.4"
            stroke-dasharray="5 5"
            opacity="0.8"
          />
          <circle cx="70" cy="60" r="2.6" fill="currentColor" />
          <circle cx="170" cy="60" r="2.6" fill="currentColor" />

          <!-- 节点内的示意短线，避免两个空白方框显得像没加载出来 -->
          <path d="M24 54h22M24 64h14" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" opacity="0.55" />
          <path d="M188 54h22M188 64h14" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" opacity="0.55" />
        </svg>
      </div>

      <h3>还没有打开的会话</h3>
      <p>
        登录并添加好友后，选择左侧会话开始聊天。<br />
        消息与文件在两端之间直连传输，服务端只负责账号与端点发现。
      </p>
    </div>
  </section>
</template>

<style scoped>
.chat {
  display: flex;
  align-items: center;
  justify-content: center;
  min-height: 0;
  background: var(--bg);
  /* 极淡的栅格底纹：让大面积深色不显得像渲染失败，同时不干扰前景 */
  background-image:
    radial-gradient(circle at 50% 0%, rgba(79, 124, 255, 0.06), transparent 55%),
    linear-gradient(to right, rgba(255, 255, 255, 0.014) 1px, transparent 1px),
    linear-gradient(to bottom, rgba(255, 255, 255, 0.014) 1px, transparent 1px);
  background-size:
    100% 100%,
    32px 32px,
    32px 32px;
}

.stage {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: var(--sp-3);
  max-width: 420px;
  padding: 0 var(--sp-6) var(--sp-7);
  text-align: center;
}

.art {
  color: var(--accent);
  opacity: 0.55;
  margin-bottom: var(--sp-1);
}

.stage h3 {
  font-size: var(--fs-lg);
  font-weight: 600;
  color: var(--text);
}

.stage p {
  font-size: var(--fs-sm);
  line-height: 1.8;
  color: var(--text-dim);
}
</style>
