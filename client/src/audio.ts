/**
 * 新消息提示音（T4.5）。
 *
 * 用 WebAudio **现场合成**，不引二进制音频资源：
 * 一个 120 ms 的双音不值得进安装包、不值得走资源清单，也不值得为它加一条
 * `bundle.resources` 配置（AGENTS §12 第 2 条：随包文件必须显式列出）。
 *
 * 两条约定：
 * - 关闭开关时**连合成都不要做**。把音量调到 0 是"还在跑但听不见"，
 *   而用户关掉提示音的意思是"别占我的音频设备"。
 * - 音频上下文只在第一次真正要响时创建。WebView2 里提前创建会在
 *   自动播放策略下一直挂起，表现为"第一次收到消息没声音"。
 */

/** 音频上下文。懒创建，全局一份：每次 new 一个会把系统音频会话堆满。 */
let context: AudioContext | null = null

/** 取（或创建）音频上下文。不可用时返回 `null`，调用方静默跳过。 */
function ensureContext(): AudioContext | null {
  if (context) return context

  // 老 WebView 里只有 `webkitAudioContext`；这里不做兼容层，
  // 拿不到就静默不响——提示音失败不该影响消息显示。
  const Ctor = window.AudioContext
  if (!Ctor) return null

  try {
    context = new Ctor()
    return context
  } catch {
    return null
  }
}

/**
 * 播放一次提示音：两个短音（上行五度），总长约 120 ms。
 *
 * 上行音比下行听起来更"来了新东西"，下行容易被当成错误提示。
 */
export function playNotify(): void {
  const ctx = ensureContext()
  if (!ctx) return

  // 被自动播放策略挂起时尝试唤醒；失败就这一声不响。
  if (ctx.state === 'suspended') void ctx.resume().catch(() => {})

  const now = ctx.currentTime
  const tones = [
    { freq: 784, start: 0, duration: 0.06 },
    { freq: 1175, start: 0.06, duration: 0.06 },
  ]

  for (const tone of tones) {
    const osc = ctx.createOscillator()
    const gain = ctx.createGain()

    osc.type = 'sine'
    osc.frequency.value = tone.freq

    // 音量压得很低：提示音是"提醒"，不是"报警"。
    // 用指数衰减而不是方波包络，避免结尾出现"咔"的爆音。
    const start = now + tone.start
    const end = start + tone.duration
    gain.gain.setValueAtTime(0.0001, start)
    gain.gain.exponentialRampToValueAtTime(0.06, start + 0.012)
    gain.gain.exponentialRampToValueAtTime(0.0001, end)

    osc.connect(gain).connect(ctx.destination)
    osc.start(start)
    osc.stop(end + 0.01)

    // 播完断开，免得节点在上下文里越积越多（长时间挂着的 IM 客户端会跑一整天）。
    osc.onended = () => {
      osc.disconnect()
      gain.disconnect()
    }
  }
}
