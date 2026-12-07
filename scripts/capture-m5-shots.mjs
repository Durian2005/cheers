/**
 * M5 交付截图采集（T5.4，可重复执行）。
 *
 * 与前四个 e2e 脚本的区别：那些脚本断言"功能对不对"，这个脚本只负责
 * **在受控的数据状态下截一套风格统一的图**——同一批次账号、同一套会话内容、
 * 同一窗口尺寸、深浅两套主题。设计文档的截图必须能互相印证，
 * 混用历史截图会出现"这个界面是哪个版本"的问题。
 *
 * 起自己的服务端（9300）+ 三个真实客户端（各独立档案/WebView2 目录/落盘目录/调试端口），
 * 走完整剧本：注册 → 加好友 → 聊天 → 文件三态 → 闪照四态 → 设置四组 → 浅色对照。
 * 截图落在 `.screenshots/m5/`（已 gitignore）。
 *
 * 用法（Windows，Node ≥ 22）：
 *   1. MongoDB 在跑（脚本自己起服务端）
 *   2. cd client && npx tauri build --debug --no-bundle
 *   3. node scripts/capture-m5-shots.mjs
 */
import { spawn } from 'node:child_process'
import {
  closeSync,
  existsSync,
  ftruncateSync,
  mkdirSync,
  openSync,
  readdirSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { deflateSync } from 'node:zlib'

const ROOT = path.resolve(import.meta.dirname, '..')
const EXE = process.env.PEERLINE_EXE ?? path.join(ROOT, 'target', 'debug', 'peerline-client.exe')
const SHOT_DIR = path.join(ROOT, '.screenshots', 'm5')

/** 与用户手动起的 9000 端口互不干扰。 */
const SERVER_BIND = process.env.PEERLINE_SHOT_BIND ?? '127.0.0.1:9300'
const SERVER_ADDR = SERVER_BIND
const SERVER_PORT = Number(SERVER_BIND.split(':').pop())

const STAMP = new Date().toISOString().replace(/[-:T]/g, '').slice(0, 14)
/**
 * 昵称按"真实用户"取：截图会出现在交付文档里，`shotb2026...` 这种脚手架名字一眼就露馅。
 * **账号编号不在这里**——它由服务端分配（`U-2026-0001`），注册后从成功横幅里读。
 */
const PASS = 'Passw0rd!2026'
let USER_A = ''
let USER_B = ''
let USER_C = ''
const SUFFIX = STAMP.slice(-4)
const NICK_A = '林知远'
const NICK_B = '陈默'
const NICK_C = '周予'

/** 文件与 WebView2 数据目录放临时区，避免污染真实档案。 */
const WORK = path.join(os.tmpdir(), `peerline-m5-shots-${STAMP}`)

const shots = []
const failures = []
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

function check(name, ok, detail = '') {
  if (!ok) failures.push(name)
  console.log(`${ok ? '[OK]  ' : '[FAIL]'} ${name}${detail ? `  -> ${detail}` : ''}`)
}

/* ========================================================================== */
/* 服务端                                                                      */
/* ========================================================================== */

function probePort(host, port, timeout = 1200) {
  return new Promise((resolve) => {
    const socket = net.connect({ host, port })
    const done = (value) => {
      socket.destroy()
      resolve(value)
    }
    socket.once('connect', () => done(true))
    socket.once('error', () => done(false))
    setTimeout(() => done(false), timeout)
  })
}

async function startServer() {
  const logFile = path.join(SHOT_DIR, `server-shot-${STAMP}.log`)
  const fd = openSync(logFile, 'w')
  const proc = spawn(
    'dotnet',
    ['run', '--project', path.join(ROOT, 'server'), '--no-launch-profile'],
    { cwd: ROOT, env: { ...process.env, PEERLINE_BIND: SERVER_BIND }, stdio: ['ignore', fd, fd] },
  )

  const host = SERVER_BIND.split(':')[0]
  const t0 = Date.now()
  while (Date.now() - t0 < 180000) {
    if (await probePort(host, SERVER_PORT)) return { proc, logFile }
    if (proc.exitCode !== null) throw new Error(`服务端启动失败（退出码 ${proc.exitCode}），见 ${logFile}`)
    await sleep(500)
  }
  throw new Error(`服务端 180 秒内没有监听 ${SERVER_BIND}，见 ${logFile}`)
}

/* ========================================================================== */
/* CDP                                                                         */
/* ========================================================================== */

class Cdp {
  constructor(port, tag) {
    this.port = port
    this.tag = tag
    this.seq = 0
    this.pending = new Map()
  }

  async waitTarget(ms = 40000) {
    const t0 = Date.now()
    while (Date.now() - t0 < ms) {
      try {
        const list = await (await fetch(`http://127.0.0.1:${this.port}/json/list`)).json()
        const page =
          list.find((t) => t.type === 'page' && t.url.includes('tauri.localhost')) ||
          list.find((t) => t.type === 'page' && t.url !== 'about:blank')
        if (page) return page.webSocketDebuggerUrl
      } catch {
        // 进程刚起，调试端口还没监听
      }
      await sleep(400)
    }
    throw new Error(`[${this.tag}] 等不到可调试页面（端口 ${this.port}）`)
  }

  async connect() {
    const url = await this.waitTarget()
    this.ws = new WebSocket(url)
    await new Promise((res, rej) => {
      this.ws.onopen = res
      this.ws.onerror = () => rej(new Error(`[${this.tag}] CDP 连接失败`))
    })
    this.ws.onmessage = (ev) => {
      const msg = JSON.parse(ev.data)
      const p = this.pending.get(msg.id)
      if (!p) return
      clearTimeout(p.timer)
      this.pending.delete(msg.id)
      if (msg.error) p.rej(new Error(JSON.stringify(msg.error)))
      else p.res(msg.result)
    }
    await this.send('Runtime.enable')
    await this.send('Page.enable')
  }

  send(method, params = {}) {
    const id = ++this.seq
    return new Promise((res, rej) => {
      const timer = setTimeout(() => {
        this.pending.delete(id)
        rej(new Error(`[${this.tag}] ${method} 超时`))
      }, 30000)
      this.pending.set(id, { res, rej, timer })
      this.ws.send(JSON.stringify({ id, method, params }))
    })
  }

  async eval(expression) {
    const r = await this.send('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true,
    })
    if (r.exceptionDetails) {
      throw new Error(
        `[${this.tag}] 页面异常：${r.exceptionDetails.text} ${r.exceptionDetails.exception?.description ?? ''}`,
      )
    }
    return r.result.value
  }

  async waitFor(expression, ms = 8000, step = 200) {
    const t0 = Date.now()
    let last
    while (Date.now() - t0 < ms) {
      last = await this.eval(expression)
      if (last) return last
      await sleep(step)
    }
    return last
  }

  /** 截图前留一帧给 CSS 动画落定，避免截到 120ms 过渡的中间态。 */
  async shot(name, delay = 260) {
    if (delay > 0) await sleep(delay)
    const r = await this.send('Page.captureScreenshot', { format: 'png' })
    const file = path.join(SHOT_DIR, `${name}.png`)
    writeFileSync(file, Buffer.from(r.data, 'base64'))
    shots.push(name)
    console.log(`[SHOT] ${name}.png`)
  }
}

/**
 * 页面侧工具。`fill` 必须走原型 setter：`v-model` 只认 `input` 事件，
 * 直接改 `el.value` 组件状态不会动。
 */
const HELPERS = `
window.__shot = {
  api(method, args) { return window.__TAURI_INTERNALS__.invoke(method, args) },
  fill(el, v) {
    if (!el) throw new Error('fill: 目标输入框不存在')
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set
    setter.call(el, v)
    el.dispatchEvent(new Event('input', { bubbles: true }))
    el.dispatchEvent(new Event('change', { bubbles: true }))
  },
  fillArea(el, v) {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set
    setter.call(el, v)
    el.dispatchEvent(new Event('input', { bubbles: true }))
  },
  byLabel(text) {
    const field = [...document.querySelectorAll('.form .field')].find(
      (f) => f.querySelector('.label')?.textContent.trim() === text
    )
    return field ? field.querySelector('input') : null
  },
  nav(label) {
    return [...document.querySelectorAll('nav.rail button.item')].find(
      (b) => b.querySelector('.label')?.textContent.trim() === label
    )
  },
  text(sel) { const e = document.querySelector(sel); return e ? e.textContent.trim() : null },
  results() {
    return [...document.querySelectorAll('.dialog .result')].map((r) => ({
      name: r.querySelector('.name')?.textContent.trim() ?? '',
      btn: r.querySelector('.btn')?.textContent.trim() ?? '',
    }))
  },
  rows() {
    return [...document.querySelectorAll('.contacts .row')].map((r) => ({
      name: r.querySelector('.name')?.textContent.trim() ?? '',
    }))
  },
  sessions() {
    return [...document.querySelectorAll('.sessions .row')].map((r) => ({
      name: r.querySelector('.name')?.textContent.trim() ?? '',
      preview: r.querySelector('.preview')?.textContent.trim() ?? '',
      badge: r.querySelector('.badge')?.textContent.trim() ?? null,
    }))
  },
  openWith(name) {
    const row = [...document.querySelectorAll('.contacts .row')].find((r) =>
      (r.querySelector('.name')?.textContent ?? '').includes(name)
    )
    if (!row) return false
    row.click()
    return true
  },
  clickBtn(text) {
    const b = [...document.querySelectorAll('button')].find(
      (x) => x.textContent.trim() === text && !x.disabled
    )
    if (b) b.click()
    return !!b
  },
  /** 按卡片文件名找卡片（文件卡片的关键态截图要指名道姓，不能取最后一个）。 */
  cardWith(name) {
    return [...document.querySelectorAll('.thread .card')].find((c) =>
      (c.querySelector('.name')?.textContent ?? '').includes(name)
    )
  },
  cardState(name) {
    const c = window.__shot.cardWith(name)
    return c ? {
      meta: c.querySelector('.meta')?.textContent.trim() ?? '',
      buttons: [...c.querySelectorAll('.actions .btn')].map((b) => b.textContent.trim()),
    } : null
  },
  clickCardBtn(name, text) {
    const c = window.__shot.cardWith(name)
    if (!c) return false
    const b = [...c.querySelectorAll('.actions .btn')].find((x) => x.textContent.trim() === text)
    if (!b) return false
    b.click()
    return true
  },
  burnText() {
    const el = [...document.querySelectorAll('.thread .burn')].pop()
    return el ? el.innerText.replace(/\\s+/g, ' ').trim() : null
  },
  dragBurn() {
    const el = [...document.querySelectorAll('.thread .burn')].pop()
    if (!el) return 'miss'
    const r = el.getBoundingClientRect()
    const base = { bubbles: true, cancelable: true, button: 0, pointerId: 1, isPrimary: true }
    el.dispatchEvent(new PointerEvent('pointerdown', { ...base, clientX: r.left + 12, clientY: r.top + 12 }))
    el.dispatchEvent(new PointerEvent('pointermove', { ...base, clientX: r.left + 46, clientY: r.top + 12 }))
    return 'ok'
  },
  pressBurn() {
    const el = [...document.querySelectorAll('.thread .burn')].pop()
    if (!el) return 'miss'
    const r = el.getBoundingClientRect()
    const base = { bubbles: true, cancelable: true, button: 0, pointerId: 1, isPrimary: true }
    el.dispatchEvent(new PointerEvent('pointerdown', { ...base, clientX: r.left + 20, clientY: r.top + 20 }))
    window.__shot._up = base
    return 'ok'
  },
  releaseBurn() {
    window.dispatchEvent(new PointerEvent('pointerup', { ...(window.__shot._up ?? {}), bubbles: true }))
    return 'ok'
  },
  /** 图片闪照的接收入口在气泡里，不在文件卡片里。 */
  clickBurnBtn(text) {
    const el = [...document.querySelectorAll('.thread .burn')].pop()
    if (!el) return false
    const b = [...el.querySelectorAll('.btn')].find((x) => x.textContent.trim() === text)
    if (!b) return false
    b.click()
    return true
  },
  burnHas(text) {
    const el = [...document.querySelectorAll('.thread .burn')].pop()
    return !!el && el.innerText.includes(text)
  },
  /** 滚到消息流底部：图片气泡比文字高，不滚会拍到被输入区裁掉一半的图。 */
  scrollBottom() {
    const t = document.querySelector('.thread')
    if (!t) return false
    t.scrollTop = t.scrollHeight
    return true
  },
}
true
`

/* ========================================================================== */
/* 客户端进程                                                                  */
/* ========================================================================== */

function launch(tag, port, filesDir) {
  const webDir = path.join(WORK, `wv-${tag}`)
  mkdirSync(webDir, { recursive: true })
  mkdirSync(filesDir, { recursive: true })

  const logFile = path.join(SHOT_DIR, `client-${tag}-${STAMP}.log`)
  const log = openSync(logFile, 'a')

  const proc = spawn(EXE, [], {
    env: {
      ...process.env,
      WEBVIEW2_USER_DATA_FOLDER: webDir,
      // `--no-sandbox` 不是产品需要，而是本机环境需要：2026-12-05 起 WebView2 的
      // 渲染进程在沙箱里起不来（页面目标 pid=0、CDP 不应答，界面一片空白）。
      // 关掉沙箱后页面正常加载；截图脚本只读界面，不涉及外部输入，风险可控。
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --no-sandbox`,
      PEERLINE_PROFILE: tag,
      PEERLINE_FILES_DIR: filesDir,
    },
    stdio: ['ignore', log, log],
  })

  return { proc, webDir, filesDir, logFile }
}

async function newClient(tag, port) {
  const filesDir = path.join(WORK, `files-${tag}`)
  const { proc, logFile } = launch(tag, port, filesDir)
  const cdp = new Cdp(port, tag)
  await cdp.connect()
  await cdp.waitFor(`document.readyState === 'complete' && !!document.querySelector('.card')`, 30000)
  // 裸 `cargo build` / `cargo test` 产出的 exe 会去连 devUrl(5173)，页面是空白的，
  // 后面每条断言都会莫名其妙地失败。先在这里把"产物不对"钉出来。
  const href = await cdp.eval(`location.href`)
  if (!String(href).includes('tauri.localhost')) {
    throw new Error(
      `[${tag}] 页面来自 ${href}，说明 exe 不是 tauri 打包产物；` +
        `先跑 cd client && npx tauri build --debug --no-bundle`,
    )
  }
  await cdp.eval(HELPERS)
  return { cdp, proc, filesDir, logFile, tag, port }
}

/** 消息流截图：先滚到底，再拍（图片闪照比文字高，不滚会被输入区裁掉）。 */
async function shotThread(cdp, name, delay = 260) {
  await cdp.eval(`window.__shot.scrollBottom()`)
  await sleep(140)
  await cdp.shot(name, delay)
}

async function closeClient(client) {  try {
    client.proc.kill()
  } catch {
    // 已退出
  }
  for (let i = 0; i < 40; i += 1) {
    if (client.proc.exitCode !== null) break
    await sleep(150)
  }
  await sleep(600)
}

/* ========================================================================== */
/* 页面动作                                                                    */
/* ========================================================================== */

async function fillAuth(cdp, tab, account, password, nickname) {
  // 登录卡片的 DOM 到位比 `.card` 稍晚：字段没渲染完就取 label 会拿到 null，
  // 之后 setter.call(null) 报的是一句没头没脑的 Illegal invocation。
  await cdp.waitFor(`document.querySelectorAll('.form .field').length >= 3`, 15000)
  await cdp.eval(`(() => {
    const t = [...document.querySelectorAll('.tabs .tab')].find(x => x.textContent.trim() === ${JSON.stringify(tab)})
    if (t) t.click()
    return true
  })()`)
  await sleep(320)

  if (tab === '注册') {
    // 注册页没有用户名：编号由服务端分配，用户只决定昵称与密码
    await cdp.eval(`(() => {
      const H = window.__shot
      H.fill(H.byLabel('服务端地址'), ${JSON.stringify(SERVER_ADDR)})
      H.fill(H.byLabel('密码'), ${JSON.stringify(password)})
      H.fill(H.byLabel('确认密码'), ${JSON.stringify(password)})
      H.fill(H.byLabel('昵称'), ${JSON.stringify(nickname)})
      return true
    })()`)
  } else {
    await cdp.eval(`(() => {
      const H = window.__shot
      H.fill(H.byLabel('服务端地址'), ${JSON.stringify(SERVER_ADDR)})
      H.fill(H.byLabel('账号编号'), ${JSON.stringify(account)})
      H.fill(H.byLabel('密码'), ${JSON.stringify(password)})
      return true
    })()`)
  }
  await sleep(180)
}

async function submitAuth(cdp) {
  await cdp.eval(
    `document.querySelector('form.form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); true`,
  )
}

async function registerAndLogin(cdp, nickname) {
  await fillAuth(cdp, '注册', '', PASS, nickname)
  await submitAuth(cdp)
  const account = await cdp.waitFor(`window.__shot.text('.banner code.account')`, 20000)
  if (!account) throw new Error(`[${cdp.tag}] 注册后没拿到账号编号`)
  await fillAuth(cdp, '登录', account, PASS, '')
  await submitAuth(cdp)
  const ok = await cdp.waitFor(`!!document.querySelector('nav.rail')`, 25000)
  if (!ok) throw new Error(`[${cdp.tag}] 注册/登录后没进主界面`)
  return account
}

async function openCompose(cdp) {
  await cdp.eval(`window.__shot.nav('联系人').click(); true`)
  await sleep(320)
  await cdp.eval(`document.querySelector('.contacts .compose').click(); true`)
  await cdp.waitFor(`!!document.querySelector('.dialog')`, 6000)
}

async function searchInDialog(cdp, username, expectName) {
  await cdp.eval(`(() => {
    window.__shot.fill(document.querySelector('.dialog .search input'), ${JSON.stringify(username)})
    return true
  })()`)
  await cdp.waitFor(
    `window.__shot.results().some(r => r.name === ${JSON.stringify(expectName)})`,
    12000,
  )
  return cdp.eval(`window.__shot.results()`)
}

async function addFriend(cdp, username, nickname, note) {
  await openCompose(cdp)
  await searchInDialog(cdp, username, nickname)
  await cdp.eval(`window.__shot.clickBtn('添加')`)
  await cdp.waitFor(`!!document.querySelector('.compose-note input')`, 6000)
  if (note) {
    await cdp.eval(`(() => {
      window.__shot.fill(document.querySelector('.compose-note input'), ${JSON.stringify(note)})
      return true
    })()`)
  }
  await cdp.eval(`window.__shot.clickBtn('发送')`)
  await sleep(700)
}

async function acceptFirstRequest(cdp) {
  await cdp.eval(`window.__shot.nav('联系人').click(); true`)
  await sleep(420)
  await cdp.eval(`document.querySelector('.contacts .entry').click(); true`)
  const appeared = await cdp.waitFor(`document.querySelectorAll('.contacts .request').length > 0`, 9000)
  if (!appeared) return false
  await cdp.eval(`window.__shot.clickBtn('同意')`)
  await cdp.waitFor(`document.querySelectorAll('.contacts .request').length === 0`, 9000)
  await cdp.eval(`document.querySelector('.contacts .back')?.click(); true`)
  return true
}

async function openChatWith(cdp, name) {
  await cdp.eval(`window.__shot.nav('联系人').click(); true`)
  await cdp.waitFor(`window.__shot.rows().length > 0`, 9000)
  const clicked = await cdp.eval(`window.__shot.openWith(${JSON.stringify(name)})`)
  if (!clicked) return false
  return cdp.waitFor(
    `!!document.querySelector('.sessions') && window.__shot.text('.head-name') === ${JSON.stringify(name)}`,
    9000,
  )
}

async function sendTextUi(cdp, text) {
  await cdp.eval(`(() => {
    window.__shot.fillArea(document.querySelector('.composer .input'), ${JSON.stringify(text)})
    return true
  })()`)
  await sleep(150)
  await cdp.eval(`document.querySelector('.composer .send').click(); true`)
  await sleep(500)
}

async function ensureLink(cdp, friendId) {
  for (let i = 0; i < 15; i += 1) {
    const reply = await cdp.eval(
      `window.__shot.api('p2p_ensure_session', { friendId: ${JSON.stringify(friendId)} })`,
    )
    if (reply?.ok) return true
    await sleep(400)
  }
  return false
}

async function friendIdOf(cdp, nickname) {
  const reply = await cdp.eval(`window.__shot.api('friend_list')`)
  return (reply?.items ?? []).find((item) => item.nickname === nickname)?.userId ?? null
}

/** 造指定大小的文件；大文件用 ftruncate 打空洞，别为了"够大"真写 190 MB。 */
function makeFile(file, bytes, { sparse = false } = {}) {
  mkdirSync(path.dirname(file), { recursive: true })
  if (sparse) {
    const fd = openSync(file, 'w')
    ftruncateSync(fd, bytes)
    closeSync(fd)
    return file
  }
  writeFileSync(file, Buffer.alloc(bytes, 0x5a))
  return file
}

/** CRC32 查表，只给 PNG 的 chunk 用。 */
const CRC_TABLE = (() => {
  const table = new Int32Array(256)
  for (let n = 0; n < 256; n += 1) {
    let c = n
    for (let k = 0; k < 8; k += 1) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1
    table[n] = c
  }
  return table
})()

function crc32(buf) {
  let c = -1
  for (let i = 0; i < buf.length; i += 1) c = CRC_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8)
  return (c ^ -1) >>> 0
}

function pngChunk(type, data) {
  const head = Buffer.alloc(4)
  head.writeUInt32BE(data.length)
  const body = Buffer.concat([Buffer.from(type, 'ascii'), data])
  const tail = Buffer.alloc(4)
  tail.writeUInt32BE(crc32(body))
  return Buffer.concat([head, body, tail])
}

/**
 * 生成**合法** PNG：闪照揭开后要经过图片预览链路，
 * 假 PNG（只有魔术字节）在界面上会变成破图，交付截图不能出现那种东西。
 *
 * 画一张渐变天空 + 太阳 + 山脊，缩放后像一张随手拍的照片。
 */
function makePng(file, variant = 'dusk') {
  const w = 720
  const h = 460
  const palette =
    variant === 'rain'
      ? { top: [58, 78, 96], bottom: [176, 196, 204], sun: [226, 232, 226], hill: [38, 50, 54] }
      : { top: [96, 138, 190], bottom: [246, 208, 158], sun: [255, 244, 210], hill: [52, 68, 62] }

  const raw = Buffer.alloc((w * 3 + 1) * h)
  const sunX = w * 0.7
  const sunY = h * 0.34
  const sunR = 54
  for (let y = 0; y < h; y += 1) {
    const row = y * (w * 3 + 1)
    raw[row] = 0 // filter: none
    const t = y / (h - 1)
    const sky = [0, 1, 2].map((i) => Math.round(palette.top[i] * (1 - t) + palette.bottom[i] * t))
    for (let x = 0; x < w; x += 1) {
      const p = row + 1 + x * 3
      const dx = x - sunX
      const dy = y - sunY
      const inSun = dx * dx + dy * dy < sunR * sunR
      // 山体轮廓按 x 变化，看起来才像地形而不是一条直线
      const hillTop = h * 0.6 + Math.sin(x / 90) * 26 + Math.cos(x / 37) * 8
      if (y > hillTop) {
        const shade = 0.85 + (y - hillTop) / h
        raw[p] = Math.min(255, palette.hill[0] * shade)
        raw[p + 1] = Math.min(255, palette.hill[1] * shade)
        raw[p + 2] = Math.min(255, palette.hill[2] * shade)
      } else if (inSun) {
        raw[p] = palette.sun[0]
        raw[p + 1] = palette.sun[1]
        raw[p + 2] = palette.sun[2]
      } else {
        // 轻微噪点，避免大面积渐变被带宽压缩成色带
        const n = ((x * 7 + y * 13) % 9) - 4
        raw[p] = Math.max(0, Math.min(255, sky[0] + n))
        raw[p + 1] = Math.max(0, Math.min(255, sky[1] + n))
        raw[p + 2] = Math.max(0, Math.min(255, sky[2] + n))
      }
    }
  }

  const ihdr = Buffer.alloc(13)
  ihdr.writeUInt32BE(w, 0)
  ihdr.writeUInt32BE(h, 4)
  ihdr[8] = 8 // bit depth
  ihdr[9] = 2 // color type: truecolor
  mkdirSync(path.dirname(file), { recursive: true })
  writeFileSync(
    file,
    Buffer.concat([
      Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
      pngChunk('IHDR', ihdr),
      pngChunk('IDAT', deflateSync(raw, { level: 9 })),
      pngChunk('IEND', Buffer.alloc(0)),
    ]),
  )
  return file
}

/** 递归列出目录下所有文件（`files/<convId>/<name>.burn` 是两层，不能只看顶层）。 */
function walkFiles(dir) {
  if (!existsSync(dir)) return []
  const out = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) out.push(...walkFiles(full))
    else out.push(full)
  }
  return out
}

/** 最新的 .burn 密文（第二张闪照用它做"密文损坏"实验）。 */
function newestBurnFile(dir) {
  const files = walkFiles(dir).filter((f) => f.endsWith('.burn'))
  if (files.length === 0) return null
  return files.sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0]
}

/* ========================================================================== */
/* 主流程                                                                      */
/* ========================================================================== */

let server = null
let A = null
let B = null
let C = null

try {
  mkdirSync(SHOT_DIR, { recursive: true })
  server = await startServer()
  console.log(`服务端已监听 ${SERVER_BIND}（日志 ${server.logFile}）`)

  /* ---------- 01/02 登录与注册 ---------- */
  A = await newClient('m5a', 9711)
  await A.cdp.waitFor(`document.querySelectorAll('.form .field').length >= 3`, 15000)
  await A.cdp.eval(`(() => {
    const H = window.__shot
    H.fill(H.byLabel('服务端地址'), ${JSON.stringify(SERVER_ADDR)})
    H.fill(H.byLabel('账号编号'), 'U-2026-0001')
    H.fill(H.byLabel('密码'), ${JSON.stringify(PASS)})
    return true
  })()`)
  await A.cdp.shot('01-login-dark')

  // 注册页截图：只有昵称与密码（编号由服务端分配）
  await fillAuth(A.cdp, '注册', '', PASS, NICK_A)
  await A.cdp.shot('02-register-dark')
  await submitAuth(A.cdp)
  USER_A = await A.cdp.waitFor(`window.__shot.text('.banner code.account')`, 20000)
  check('A 注册拿到编号', /^U-\d{4}-\d{4,}$/.test(USER_A), String(USER_A))

  await fillAuth(A.cdp, '登录', USER_A, PASS, '')
  await submitAuth(A.cdp)
  check('A 登录进主界面', !!(await A.cdp.waitFor(`!!document.querySelector('nav.rail')`, 25000)))

  B = await newClient('m5b', 9712)
  USER_B = await registerAndLogin(B.cdp, NICK_B)
  C = await newClient('m5c', 9713)
  USER_C = await registerAndLogin(C.cdp, NICK_C)

  /* ---------- 04 加好友：搜索结果 ---------- */
  // 先让丙给甲发一条申请，甲侧才有"待处理 + 红点"可截
  await openCompose(C.cdp)
  await searchInDialog(C.cdp, USER_A, NICK_A)
  await C.cdp.eval(`window.__shot.clickBtn('添加')`)
  await C.cdp.waitFor(`!!document.querySelector('.compose-note input')`, 6000)
  await C.cdp.eval(`(() => {
    window.__shot.fill(document.querySelector('.compose-note input'), '一起做期末项目？')
    return true
  })()`)
  await C.cdp.eval(`window.__shot.clickBtn('发送')`)
  await sleep(900)

  await openCompose(A.cdp)
  await searchInDialog(A.cdp, USER_B, NICK_B)
  await A.cdp.shot('03-add-friend-search')
  await A.cdp.eval(`document.querySelector('.dialog .close').click(); true`)
  await sleep(400)

  /* ---------- 04 待处理申请（红点在导航栏） ---------- */
  await A.cdp.eval(`window.__shot.nav('联系人').click(); true`)
  await sleep(400)
  // 「新的朋友」是联系人页里的一级入口，申请列表要点进去才渲染
  await A.cdp.eval(`document.querySelector('.contacts .entry').click(); true`)
  const hasRequest = await A.cdp.waitFor(
    `document.querySelectorAll('.contacts .request').length > 0`,
    9000,
  )
  check('甲侧出现待处理申请', !!hasRequest)
  await A.cdp.shot('04-friend-requests')
  await A.cdp.eval(`window.__shot.clickBtn('同意')`)
  await A.cdp.waitFor(`document.querySelectorAll('.contacts .request').length === 0`, 9000)
  await A.cdp.eval(`document.querySelector('.contacts .back')?.click(); true`)
  await sleep(600)

  /* ---------- 与乙建立好友关系 ---------- */
  await addFriend(A.cdp, USER_B, NICK_B, '组会后一起对下协议？')
  await sleep(900)
  await acceptFirstRequest(B.cdp)
  await sleep(800)
  await openChatWith(A.cdp, NICK_B)
  await openChatWith(B.cdp, NICK_A)

  /* ---------- 会话内容（截图要有真实上下文） ---------- */
  // 客户端没有"取自己 userId"的命令，改从丙的好友列表里取（甲已同意丙，反向可见）
  const aIdForC = await friendIdOf(C.cdp, NICK_A)
  check('取到甲的 userId（经丙的好友列表）', !!aIdForC)

  const aBId = await friendIdOf(A.cdp, NICK_B)
  check('取到乙的 userId', !!aBId)
  await ensureLink(A.cdp, aBId)

  await sendTextUi(A.cdp, '下午三点的组会还开吗？')
  await sendTextUi(B.cdp, '开，我把协议改动整理好了，等会儿一起过一遍。')
  await sendTextUi(A.cdp, '好，顺便看下文件传输取消那段逻辑。')
  await sendTextUi(B.cdp, '嗯，取消之后写锁要立刻释放，上次就是这儿卡住的。')
  await sendTextUi(A.cdp, '我在客户端补了兜底，晚点发你一份新的。')
  await sendTextUi(B.cdp, '断线重连也会按墓碑收尾吗？')
  await sendTextUi(A.cdp, '会，重连先清在途表，再按序补发。')
  await sendTextUi(B.cdp, '那我这边把验收脚本也跑一遍。')
  await sendTextUi(A.cdp, '好，跑完把日志发我。')

  // 与周予先走一个来回：甲的客户端发起 P2P，链路起来后再制造"未读"，
  // 否则新好友的第一条消息可能因为双端同时发起被判重而卡在待发队列里
  // （duplicate_connection，日志里能看到）。截图要的是真实的多会话状态，
  // 不是一条永远停在"等待对方上线"的气泡。
  if (!(await openChatWith(C.cdp, NICK_A))) throw new Error('[周予] 打不开与林知远的会话')
  if (!(await openChatWith(A.cdp, NICK_C))) throw new Error('[林知远] 打不开与周予的会话')
  await sendTextUi(A.cdp, '文档我放在共享盘了，回头你看下。')
  const cGotFirst = await C.cdp.waitFor(
    `[...document.querySelectorAll('.thread .bubble')].some(b => b.textContent.includes('共享盘'))`,
    20000,
  )
  check('周予收到林知远的第一条消息（P2P 已就绪）', !!cGotFirst)
  await sendTextUi(C.cdp, '好，我今晚看。')
  const aGotReply = await A.cdp.waitFor(
    `[...document.querySelectorAll('.thread .bubble')].some(b => b.textContent.includes('今晚看'))`,
    20000,
  )
  check('林知远收到周予的回复', !!aGotReply)

  // 切回陈默的会话，再让周予发一条 → 主界面截图里"消息"与"周予"都带未读角标
  if (!(await openChatWith(A.cdp, NICK_B))) throw new Error('[林知远] 回不到与陈默的会话')
  await sendTextUi(C.cdp, '第三版我标了几处疑问，明天对一下。')
  const cUnread = await A.cdp.waitFor(
    `window.__shot.sessions().some(s => s.name === ${JSON.stringify(NICK_C)} && s.badge === '1')`,
    20000,
  )
  check('甲侧周予会话出现未读角标', !!cUnread, JSON.stringify(await A.cdp.eval(`window.__shot.sessions()`)))

  await shotThread(A.cdp, '05-main-three-columns-dark')

  /* ---------- 10 正在输入 ---------- */
  await A.cdp.eval(`(() => {
    window.__shot.fillArea(document.querySelector('.composer .input'), '我把取消的时序也说一下')
    return true
  })()`)
  const typingOn = await B.cdp.waitFor(`!!document.querySelector('.typing')`, 9000)
  check('乙侧出现「正在输入…」', !!typingOn)
  await B.cdp.shot('10-typing')
  await A.cdp.eval(`(() => {
    window.__shot.fillArea(document.querySelector('.composer .input'), '')
    return true
  })()`)
  await sleep(900)

  /* ---------- 06/07/08 文件三态（大文件才抓得到传输中） ---------- */
  const video = makeFile(path.join(WORK, 'src', '演示视频-10分钟.mp4'), 190 * 1024 * 1024, {
    sparse: true,
  })
  const sendVideo = await A.cdp.eval(
    `window.__shot.api('send_file', { friendId: ${JSON.stringify(aBId)}, path: ${JSON.stringify(video)}, burn: false })`,
  )
  check('大文件发送被受理', !!sendVideo?.ok, JSON.stringify(sendVideo))

  const offerAppeared = await B.cdp.waitFor(
    `!!window.__shot.cardState('演示视频-10分钟.mp4')`,
    20000,
  )
  check('乙侧出现待接收卡片', !!offerAppeared)
  await B.cdp.shot('06-file-offer')

  await B.cdp.eval(`window.__shot.clickCardBtn('演示视频-10分钟.mp4', '接收')`)
  const transferring = await B.cdp.waitFor(
    `(() => {
      const s = window.__shot.cardState('演示视频-10分钟.mp4')
      return !!s && (s.meta.includes('接收中') || s.meta.includes('%') || s.buttons.includes('取消'))
    })()`,
    15000,
  )
  check('乙侧进入传输中', !!transferring, JSON.stringify(await B.cdp.eval(`window.__shot.cardState('演示视频-10分钟.mp4')`)))
  // 190 MB 走本机环回只要几百毫秒，截图不能再等 260ms 的过渡延时，否则拍到的是"已完成"
  await B.cdp.shot('07-file-transferring', 60)

  // 取消从发送方发起：接收方那张卡上的「取消」要在传输中才出现，
  // 等它渲染出来文件可能已经传完；`cancel_file` 是用户真实可用的入口，时序可控。
  const canceledReply = await A.cdp.eval(
    `window.__shot.api('cancel_file', { friendId: ${JSON.stringify(aBId)}, fileId: ${JSON.stringify(sendVideo.fileId)} })`,
  )
  check('发送方取消被受理', !!canceledReply?.ok, JSON.stringify(canceledReply))
  const canceled = await B.cdp.waitFor(
    `(window.__shot.cardState('演示视频-10分钟.mp4')?.meta ?? '').includes('已取消')`,
    15000,
  )
  check('乙侧卡片变「已取消」', !!canceled, JSON.stringify(await B.cdp.eval(`window.__shot.cardState('演示视频-10分钟.mp4')`)))
  await B.cdp.shot('08-file-canceled')

  /* ---------- 09 文件完成 ---------- */
  const doc = makeFile(path.join(WORK, 'src', 'PeerLine-设计文档-v3.pdf'), 18 * 1024 * 1024)
  const sendDoc = await A.cdp.eval(
    `window.__shot.api('send_file', { friendId: ${JSON.stringify(aBId)}, path: ${JSON.stringify(doc)}, burn: false })`,
  )
  check('设计文档发送被受理', !!sendDoc?.ok, JSON.stringify(sendDoc))
  await B.cdp.waitFor(`!!window.__shot.cardState('PeerLine-设计文档-v3.pdf')`, 20000)
  await B.cdp.eval(`window.__shot.clickCardBtn('PeerLine-设计文档-v3.pdf', '接收')`)
  const docDone = await B.cdp.waitFor(
    `(window.__shot.cardState('PeerLine-设计文档-v3.pdf')?.meta ?? '').includes('已完成')`,
    90000,
  )
  check('乙侧设计文档卡片已完成', !!docDone, JSON.stringify(await B.cdp.eval(`window.__shot.cardState('PeerLine-设计文档-v3.pdf')`)))
  await B.cdp.shot('09-file-done')

  /* ---------- 11/12/13 文字闪照三态 ---------- */
  const burnLine = '这段话看完就没了，别截图。'
  const sendBurn = await A.cdp.eval(
    `window.__shot.api('send_text', { friendId: ${JSON.stringify(aBId)}, content: ${JSON.stringify(burnLine)}, msgId: null, burn: true })`,
  )
  check('文字闪照发送被受理', !!sendBurn?.ok, JSON.stringify(sendBurn))
  const veiled = await B.cdp.waitFor(`window.__shot.burnText()?.includes('█')`, 15000)
  check('乙侧出现文字闪照遮罩', !!veiled, String(await B.cdp.eval(`window.__shot.burnText()`)))
  await shotThread(B.cdp, '11-burn-text-veiled')

  await B.cdp.eval(`window.__shot.dragBurn()`)
  const revealed = await B.cdp.waitFor(
    `[...document.querySelectorAll('.thread .plain')].some(e => e.textContent.includes(${JSON.stringify(burnLine)}))`,
    9000,
  )
  check('拖动后揭开原文', !!revealed)
  await shotThread(B.cdp, '12-burn-text-revealed')

  const burned = await B.cdp.waitFor(`window.__shot.burnHas('消息已销毁')`, 14000)
  check('倒计时结束变「消息已销毁」', !!burned, String(await B.cdp.eval(`window.__shot.burnText()`)))
  await shotThread(B.cdp, '13-burn-text-burned')

  /* ---------- 14/15 图片闪照：待接收 → 揭开 ---------- */
  const img1 = makePng(path.join(WORK, 'src', '山间小路.png'), 'dusk')
  const sendImg1 = await A.cdp.eval(
    `window.__shot.api('send_file', { friendId: ${JSON.stringify(aBId)}, path: ${JSON.stringify(img1)}, burn: true })`,
  )
  check('图片闪照发送被受理', !!sendImg1?.ok, JSON.stringify(sendImg1))
  const imgOffer = await B.cdp.waitFor(`window.__shot.burnHas('闪照')`, 20000)
  check('乙侧图片闪照待接收', !!imgOffer, String(await B.cdp.eval(`window.__shot.burnText()`)))
  await shotThread(B.cdp, '14-burn-image-offer')

  await B.cdp.eval(`window.__shot.clickBurnBtn('接收')`)
  const imgReady = await B.cdp.waitFor(`window.__shot.burnHas('长按查看')`, 60000)
  check('图片闪照接收完成（长按查看）', !!imgReady, String(await B.cdp.eval(`window.__shot.burnText()`)))
  await B.cdp.eval(`window.__shot.pressBurn()`)
  const imgRevealed = await B.cdp.waitFor(`!!document.querySelector('.thread .revealed-image')`, 9000)
  check('长按揭开图片', !!imgRevealed)
  await shotThread(B.cdp, '15-burn-image-revealed')
  await B.cdp.eval(`window.__shot.releaseBurn()`)
  await B.cdp.waitFor(`window.__shot.burnHas('消息已销毁')`, 12000)

  /* ---------- 16 解密失败：把密文改坏再长按 ---------- */
  const img2 = makePng(path.join(WORK, 'src', '窗外的雨.png'), 'rain')
  const sendImg2 = await A.cdp.eval(
    `window.__shot.api('send_file', { friendId: ${JSON.stringify(aBId)}, path: ${JSON.stringify(img2)}, burn: true })`,
  )
  check('第二张图片闪照被受理', !!sendImg2?.ok, JSON.stringify(sendImg2))
  await B.cdp.waitFor(`window.__shot.burnHas('闪照')`, 20000)
  await B.cdp.eval(`window.__shot.clickBurnBtn('接收')`)
  const img2Ready = await B.cdp.waitFor(`window.__shot.burnHas('长按查看')`, 60000)
  check('第二张图片闪照接收完成', !!img2Ready)

  const cipher = newestBurnFile(B.filesDir)
  check('找到第二张闪照的密文', !!cipher, String(cipher))
  if (cipher) {
    const len = statSync(cipher).size
    // 长度不变、内容全废：模拟"磁盘上的密文损坏"，解密必须失败而不是崩
    writeFileSync(cipher, Buffer.alloc(len, 0x00))
    await sleep(400)
  }
  await B.cdp.eval(`window.__shot.pressBurn()`)
  const corrupted = await B.cdp.waitFor(`window.__shot.burnHas('闪照已损坏')`, 15000)
  check('密文损坏 → 「闪照已损坏」', !!corrupted, String(await B.cdp.eval(`window.__shot.burnText()`)))
  await shotThread(B.cdp, '16-burn-decrypt-failed')
  await B.cdp.eval(`window.__shot.releaseBurn()`)

  /* ---------- 17–20 设置四分组（深色） ---------- */
  await A.cdp.eval(`window.__shot.nav('设置').click(); true`)
  await A.cdp.waitFor(`!!document.querySelector('.settings')`, 8000)
  await A.cdp.shot('17-settings-profile-dark')

  for (const [label, name] of [
    ['外观', '18-settings-appearance-dark'],
    ['消息', '19-settings-message-dark'],
    ['关于', '20-settings-about-dark'],
  ]) {
    await A.cdp.eval(`(() => {
      const b = [...document.querySelectorAll('.settings .side-item')].find(x => x.textContent.trim() === ${JSON.stringify(label)})
      if (b) b.click()
      return !!b
    })()`)
    await sleep(420)
    await A.cdp.shot(name)
  }

  /* ---------- 21/22 浅色对照 ---------- */
  await A.cdp.eval(`(() => {
    const b = [...document.querySelectorAll('.settings .side-item')].find(x => x.textContent.trim() === '外观')
    if (b) b.click()
    return !!b
  })()`)
  await sleep(400)
  const lightBtn = await A.cdp.eval(`(() => {
    const b = document.querySelector('.settings .theme-choice.light')
    if (!b) return false
    b.click()
    return true
  })()`)
  check('切到浅色主题', lightBtn)
  await sleep(700)
  await A.cdp.shot('21-settings-appearance-light')

  await openChatWith(A.cdp, NICK_B)
  await sleep(700)
  await shotThread(A.cdp, '22-main-light')

  /* ---------- 汇总 ---------- */
  console.log(`\n截图 ${shots.length} 张 → ${SHOT_DIR}`)
  console.log(`预检查失败 ${failures.length} 项${failures.length ? `：${failures.join(' / ')}` : ''}`)
  if (failures.length > 0) process.exitCode = 1
} finally {
  for (const client of [A, B, C]) {
    if (client) await closeClient(client)
  }
  try {
    server?.proc.kill()
  } catch {
    // 已退出
  }
  console.log(`临时数据（含接收到的文件）留在 ${WORK}`)
}
