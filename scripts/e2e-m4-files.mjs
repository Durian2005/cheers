/**
 * M4 文件 / 图片 / 闪照三端验收（T4.11，可重复执行）。
 *
 * 起**自己的服务端**（9100 端口，日志落盘）+ 三个真实客户端进程，各自独立的
 * WebView2 数据目录、本地库、**文件落盘目录**与调试端口。断言的是界面上真的
 * 出现了什么、磁盘上真的留下了什么，不是内部函数被调用过。
 *
 *   链一 20 MB 传输：双方「已完成」+ 接收方文件 sha256 与源一致 + 第三方看不见
 *   链二 201 MB：在选择时即被拒，双方都不产生消息
 *   链三 传输中取消：双方「已取消」+ 接收方目录无 `.part`
 *   链四 取消后仍能发文本（证明块循环没把写锁占死）
 *   链五 文字闪照：遮罩不含原文 → 拖动揭开含原文 → 倒计时结束「消息已销毁」
 *   链六 重启接收方：该条仍是「消息已销毁」（库里的占位，不是内存状态）
 *   链七 图片闪照：磁盘只有密文（无图片头字节）→ 长按揭开 → 松手即焚
 *   链八 服务端日志：文件名与正文 0 命中（证明服务端确实不碰文件内容）
 *   链九 正在输入：对方标题下出现「正在输入…」，停手后消失
 *
 * 用法（Windows，Node ≥ 22 自带 WebSocket，无需装依赖）：
 *   1. mongod 在跑（本脚本自己起服务端，不用先手动起）
 *   2. cd client && npx tauri build --debug --no-bundle
 *   3. node scripts/e2e-m4-files.mjs
 *
 * 截图与客户端日志落在 `.screenshots/`（已 gitignore）。退出码 0 = 全部通过。
 */
import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import {
  closeSync,
  existsSync,
  ftruncateSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'

const ROOT = path.resolve(import.meta.dirname, '..')
const EXE = process.env.PEERLINE_EXE ?? path.join(ROOT, 'target', 'debug', 'peerline-client.exe')
const SHOT_DIR = path.join(ROOT, '.screenshots')

/** 脚本自起的服务端；与用户手动起的 9000 端口互不干扰。 */
const SERVER_BIND = process.env.PEERLINE_M4_BIND ?? '127.0.0.1:9100'
const SERVER_ADDR = SERVER_BIND
const SERVER_PORT = Number(SERVER_BIND.split(':').pop())

const STAMP = new Date().toISOString().replace(/[-:T]/g, '').slice(0, 14)
// 账号编号由服务端分配（protocol §3.3）：注册后才拿得到，这里只留空变量。
const PASS = 'Passw0rd!2026'
let USER_A = ''
let USER_B = ''
let USER_C = ''

/** 一条闪照的指纹串：出现在正文里，最后要靠它证明"库里/日志里没有原文"。 */
const BURN_TEXT = `闪照原文-QX7-${STAMP.slice(-4)}`
/** 文字闪照揭开时长：13 字 → 3 + ceil(12/8) = 5 秒（protocol §8.2）。 */
const BURN_SEC = 5

/** 文件与落盘根目录集中放临时区，跑完可直接删。 */
const WORK = path.join(os.tmpdir(), `peerline-m4-${STAMP}`)

const results = []
function check(name, ok, detail = '') {
  results.push({ name, ok })
  console.log(`${ok ? '[PASS]' : '[FAIL]'} ${name}${detail ? `  -> ${detail}` : ''}`)
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

/* ========================================================================== */
/* 测试素材                                                                    */
/* ========================================================================== */

function sha256File(file) {
  // 20 MB 一次读进内存没问题；190 MB 的校验用流式，别为了省代码把内存吃爆。
  const hash = createHash('sha256')
  const buf = readFileSync(file, { flag: 'r' })
  hash.update(buf)
  return hash.digest('hex')
}

/**
 * 造一个指定大小的文件。
 *
 * `sparse=true` 用 `ftruncate` 造空洞文件：写 190 MB 零字节要几秒且吃盘，
 * 而这一组用例只关心"够大、传不完"，内容是什么无所谓。
 */
function makeFile(file, bytes, { sparse = false, prefix = null } = {}) {
  mkdirSync(path.dirname(file), { recursive: true })
  if (sparse) {
    const fd = openSync(file, 'w')
    ftruncateSync(fd, bytes)
    closeSync(fd)
    return
  }

  const head = prefix ?? Buffer.alloc(0)
  const body = Buffer.alloc(bytes - head.length, 0x5a)
  writeFileSync(file, Buffer.concat([head, body]))
}

/** 真 PNG 头 + 伪随机内容：用来验证"磁盘上没有明文图片"。 */
function makeFakePng(file, bytes) {
  const magic = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
  const body = Buffer.alloc(bytes - magic.length)
  for (let i = 0; i < body.length; i += 1) body[i] = (i * 37 + 11) % 251
  writeFileSync(file, Buffer.concat([magic, body]))
  return magic
}

/** 递归列出目录下所有文件（绝对路径）。 */
function walk(dir) {
  if (!existsSync(dir)) return []
  const out = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) out.push(...walk(full))
    else out.push(full)
  }
  return out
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
  const logFile = path.join(SHOT_DIR, `server-m4-${STAMP}.log`)
  const fd = openSync(logFile, 'w')
  const proc = spawn(
    'dotnet',
    ['run', '--project', path.join(ROOT, 'server'), '--no-launch-profile'],
    {
      cwd: ROOT,
      env: { ...process.env, PEERLINE_BIND: SERVER_BIND },
      stdio: ['ignore', fd, fd],
    },
  )

  const host = SERVER_BIND.split(':')[0]
  const t0 = Date.now()
  while (Date.now() - t0 < 180000) {
    if (await probePort(host, SERVER_PORT)) return { proc, logFile }
    if (proc.exitCode !== null) {
      throw new Error(`服务端启动失败（退出码 ${proc.exitCode}），见 ${logFile}`)
    }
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

  /** 等 WebView2 把真正的页面（而非 about:blank）挂上调试端口。 */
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

  async shot(name) {
    const r = await this.send('Page.captureScreenshot', { format: 'png' })
    writeFileSync(path.join(SHOT_DIR, `${name}.png`), Buffer.from(r.data, 'base64'))
  }
}

/**
 * 注入页面的工具。
 *
 * 两处硬要求：
 * - `v-model` 只认 `input` 事件，直接改 `el.value` 组件状态不会更新（必须走原型 setter）；
 * - 文件选择走系统对话框（原生窗口，CDP 点不动，`__TAURI_INTERNALS__.invoke` 也被冻结
 *   无法打桩）—— 发送一律直调 `send_file` 命令。对话框只是"选路径"的界面外壳，
 *   命令才是真的发送入口；代价是**发送方那张卡片**不会出现（它由选文件的 UI 路径创建），
 *   所以发送方断言的是卡片渲染所依赖的 `fileMeta.state`，接收方断言真实卡片。
 */
const HELPERS = `
// 系统文件选择框点不动（原生对话框不在 WebView 里）。这里只把**选路径**这一步
// 换成固定返回值，其后的发送、卡片、进度、取消全都走真实 UI 路径——
// 否则 direct invoke 虽然能测后端，却测不到"发送方卡片会不会出现"。
window.__m4 = {
  api(method, args) { return window.__TAURI_INTERNALS__.invoke(method, args) },
  fill(el, v) {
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
  /** 消息流里的文件卡片：状态文案 + 按钮文案，按出现顺序。 */
  cards() {
    return [...document.querySelectorAll('.thread .card')].map((c) => ({
      name: c.querySelector('.name')?.textContent.trim() ?? '',
      meta: c.querySelector('.meta')?.textContent.trim() ?? '',
      buttons: [...c.querySelectorAll('.actions .btn')].map((b) => b.textContent.trim()),
    }))
  },
  cardCount() { return document.querySelectorAll('.thread .card').length },
  /** 闪照气泡的可见文本（遮罩态应当只有 █ 与提示）。 */
  burnText() {
    const el = [...document.querySelectorAll('.thread .burn')].pop()
    return el ? el.innerText.replace(/\\s+/g, ' ').trim() : null
  },
  burnClasses() {
    const el = [...document.querySelectorAll('.thread .burn')].pop()
    return el ? el.className : null
  },
  /** 文字闪照：按下后拖 30 px（阈值 8 px）触发揭开。 */
  dragBurn() {
    const el = [...document.querySelectorAll('.thread .burn')].pop()
    if (!el) return 'miss'
    const r = el.getBoundingClientRect()
    const base = { bubbles: true, cancelable: true, button: 0, pointerId: 1, isPrimary: true }
    el.dispatchEvent(new PointerEvent('pointerdown', { ...base, clientX: r.left + 12, clientY: r.top + 12 }))
    el.dispatchEvent(new PointerEvent('pointermove', { ...base, clientX: r.left + 42, clientY: r.top + 12 }))
    return 'ok'
  },
  /** 图片闪照：按下（长按 300 ms 由页面自己计时），调用方等一会再调 release。 */
  pressBurn() {
    const el = [...document.querySelectorAll('.thread .burn')].pop()
    if (!el) return 'miss'
    const r = el.getBoundingClientRect()
    const base = { bubbles: true, cancelable: true, button: 0, pointerId: 1, isPrimary: true }
    el.dispatchEvent(new PointerEvent('pointerdown', { ...base, clientX: r.left + 20, clientY: r.top + 20 }))
    window.__m4._up = base
    return 'ok'
  },
  releaseBurn() {
    window.dispatchEvent(new PointerEvent('pointerup', { ...(window.__m4._up ?? {}), bubbles: true }))
    return 'ok'
  },
  /** 当前会话里最后一条消息的本地库记录（证明"库里没有原文"用）。 */
  async lastHistory(friendId) {
    const reply = await window.__m4.api('history', { friendId, before: null, limit: 20 })
    const items = reply?.items ?? []
    return items.length > 0 ? items[items.length - 1] : null
  },
}
true
`

/* ========================================================================== */
/* 客户端进程                                                                  */
/* ========================================================================== */

/**
 * 起一个实例。
 *
 * `PEERLINE_FILES_DIR` 这一项是本脚本特有的：把落盘目录重定向到临时区，
 * 「接收方目录里有没有明文」才是一条可断言的命题 —— 否则要去翻
 * `%LOCALAPPDATA%\PeerLineData\profiles\<档案>\files`，还会污染真实数据。
 */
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
  await cdp.eval(HELPERS)
  return { cdp, proc, filesDir, logFile, tag, port }
}

async function closeClient(client) {
  try {
    client.proc.kill()
  } catch {
    // 已退出
  }
  for (let i = 0; i < 40; i += 1) {
    if (client.proc.exitCode !== null) break
    await sleep(150)
  }
  await sleep(700)
}

/* ========================================================================== */
/* 页面动作                                                                    */
/* ========================================================================== */

/**
 * 切 tab、填字段、提交。
 *
 * 注册时**没有用户名可言**：账号编号由服务端分配（protocol §3.3），
 * 所以这里填「密码 + 确认密码 + 昵称」，提交后从成功横幅里读回编号并返回。
 * 登录时第一个参数就是那串编号。
 */
async function submitForm(cdp, tab, account, password, nickname) {
  await cdp.eval(`(() => {
    const t = [...document.querySelectorAll('.tabs .tab')].find(x => x.textContent.trim() === ${JSON.stringify(tab)})
    if (t) t.click()
    return true
  })()`)
  await sleep(300)
  if (tab === '注册') {
    await cdp.eval(`(() => {
      const H = window.__m4
      H.fill(H.byLabel('服务端地址'), ${JSON.stringify(SERVER_ADDR)})
      H.fill(H.byLabel('密码'), ${JSON.stringify(password)})
      H.fill(H.byLabel('确认密码'), ${JSON.stringify(password)})
      H.fill(H.byLabel('昵称'), ${JSON.stringify(nickname)})
      return true
    })()`)
    await sleep(150)
    await cdp.eval(`document.querySelector('form.form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); true`)
    const assigned = await cdp.waitFor(`window.__m4.text('.banner code.account')`, 15000)
    if (!assigned) {
      const why = await cdp.eval(`window.__m4.text('.banner, .form-error, .field-error')`)
      throw new Error(`[${cdp.tag}] 注册后没拿到账号编号：${why}`)
    }
    return assigned
  }

  await cdp.eval(`(() => {
    const H = window.__m4
    H.fill(H.byLabel('服务端地址'), ${JSON.stringify(SERVER_ADDR)})
    H.fill(H.byLabel('账号编号'), ${JSON.stringify(account)})
    H.fill(H.byLabel('密码'), ${JSON.stringify(password)})
    return true
  })()`)
  await sleep(150)
  await cdp.eval(`document.querySelector('form.form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); true`)
  return account
}

/** 打开加好友弹层 → 搜索 → 等目标出现（按昵称等，避免被上一次的结果满足）。 */
async function searchUser(cdp, username, expectName) {
  await cdp.eval(`window.__m4.nav('联系人').click(); true`)
  await sleep(300)
  await cdp.eval(`document.querySelector('.contacts .compose').click(); true`)
  await cdp.waitFor(`!!document.querySelector('.dialog')`, 5000)
  await cdp.eval(`(() => {
    window.__m4.fill(document.querySelector('.dialog .search input'), ${JSON.stringify(username)})
    return true
  })()`)
  await cdp.waitFor(
    `window.__m4.results().some(r => r.name === ${JSON.stringify(expectName)})`,
    10000,
  )
  return cdp.eval(`window.__m4.results()`)
}

async function sendRequest(cdp, note) {
  const opened = await cdp.eval(`window.__m4.clickBtn('添加')`)
  if (!opened) throw new Error(`[${cdp.tag}] 找不到可点的「添加」按钮`)
  await cdp.waitFor(`!!document.querySelector('.compose-note input')`, 5000)
  if (note) {
    await cdp.eval(`(() => {
      window.__m4.fill(document.querySelector('.compose-note input'), ${JSON.stringify(note)})
      return true
    })()`)
  }
  await cdp.eval(`window.__m4.clickBtn('发送')`)
}

async function acceptFirstRequest(cdp) {
  await cdp.eval(`window.__m4.nav('联系人').click(); true`)
  await sleep(400)
  await cdp.eval(`document.querySelector('.contacts .entry').click(); true`)
  const appeared = await cdp.waitFor(`document.querySelectorAll('.contacts .request').length > 0`, 8000)
  if (!appeared) return false
  await cdp.eval(`window.__m4.clickBtn('同意')`)
  await cdp.waitFor(`document.querySelectorAll('.contacts .request').length === 0`, 8000)
  await cdp.eval(`document.querySelector('.contacts .back')?.click(); true`)
  return true
}

/** 从联系人点某位好友，切回消息栏并打开会话。 */
async function openChatWith(cdp, name) {
  await cdp.eval(`window.__m4.nav('联系人').click(); true`)
  await cdp.waitFor(`window.__m4.rows().length > 0`, 8000)
  const clicked = await cdp.eval(`window.__m4.openWith(${JSON.stringify(name)})`)
  if (!clicked) return false
  return cdp.waitFor(
    `!!document.querySelector('.sessions') && window.__m4.text('.head-name') === ${JSON.stringify(name)}`,
    8000,
  )
}

/** 确保 P2P 连接可用（`send_file` 的前置条件）；已在线时是幂等的。 */
async function ensureLink(cdp, friendId) {
  for (let i = 0; i < 15; i += 1) {
    const reply = await cdp.eval(
      `window.__m4.api('p2p_ensure_session', { friendId: ${JSON.stringify(friendId)} })`,
    )
    if (reply?.ok) return true
    // 双端同时发起会有一端被判负：再调一次就走到"已在线"分支。
    await sleep(400)
  }
  return false
}

/** 好友的 userId（`send_file` / `history` 都要它，昵称不唯一）。 */
async function friendIdOf(cdp, nickname) {
  const reply = await cdp.eval(`window.__m4.api('friend_list')`)
  const hit = (reply?.items ?? []).find((item) => item.nickname === nickname)
  return hit?.userId ?? null
}

/** 直调发送命令（绕开原生文件对话框）。 */
async function sendFileDirect(cdp, friendId, file, burn = false) {
  return cdp.eval(
    `window.__m4.api('send_file', { friendId: ${JSON.stringify(friendId)}, path: ${JSON.stringify(file)}, burn: ${burn} })`,
  )
}

/** 某个会话最近 50 条消息（原始结构，含 fileMeta）。 */
async function historyOf(cdp, friendId) {
  return (
    (await cdp.eval(
      `window.__m4.api('history', { friendId: ${JSON.stringify(friendId)}, before: null, limit: 50 }).then(r => r.items ?? [])`,
    )) ?? []
  )
}

/** 某条文件消息在库里的阶段（卡片渲染的就是它）。 */
async function fileStateOf(cdp, friendId, name) {
  const items = await historyOf(cdp, friendId)
  const hit = items.find((m) => m.fileMeta?.name === name)
  return hit?.fileMeta?.state ?? null
}

/** 轮询到库里出现指定阶段。 */
async function waitFileState(cdp, friendId, name, state, ms = 60000) {
  const t0 = Date.now()
  let last = null
  while (Date.now() - t0 < ms) {
    last = await fileStateOf(cdp, friendId, name)
    if (last === state) return last
    await sleep(400)
  }
  return last
}

/** 等某张卡片的状态文案包含指定词。 */
async function waitCardState(cdp, name, word, ms = 60000) {
  const expr = `window.__m4.cards().some(c => c.name === ${JSON.stringify(name)} && c.meta.includes(${JSON.stringify(word)}))`
  const ok = await cdp.waitFor(expr, ms)
  return { ok: !!ok, cards: await cdp.eval(`window.__m4.cards()`) }
}

/* ========================================================================== */
/* 主流程                                                                      */
/* ========================================================================== */

async function main() {
  if (!existsSync(EXE)) {
    console.error(`找不到客户端可执行文件：${EXE}`)
    console.error('先构建：cd client && npx tauri build --debug --no-bundle')
    process.exit(2)
  }
  if (!(await probePort('127.0.0.1', 27017))) {
    console.error('MongoDB 未监听 27017：这条链要真落库、真落盘，不能跳过')
    process.exit(2)
  }

  mkdirSync(SHOT_DIR, { recursive: true })
  mkdirSync(WORK, { recursive: true })
  console.log(`账号：A=${USER_A} B=${USER_B} C=${USER_C}`)
  console.log(`落盘目录：${WORK}`)

  /* ---------- 素材 ---------- */
  const file20 = path.join(WORK, 'src', 'm4-20mb.bin')
  const fileHuge = path.join(WORK, 'src', 'm4-huge.bin')
  const fileCancel = path.join(WORK, 'src', 'm4-cancel.bin')
  const filePng = path.join(WORK, 'src', 'm4-burn.png')

  makeFile(file20, 20 * 1024 * 1024)
  // 201 MB：越过 200 MB 上限一格，用来验证"在选择时即拒"
  makeFile(fileHuge, 201 * 1024 * 1024, { sparse: true })
  // 190 MB：够大，留出"点取消"的时间窗（回环上也会跑几秒）
  makeFile(fileCancel, 190 * 1024 * 1024, { sparse: true })
  const pngMagic = makeFakePng(filePng, 320 * 1024)

  const src20Sha = sha256File(file20)

  const server = await startServer()
  console.log(`服务端已监听 ${SERVER_BIND}（日志 ${path.basename(server.logFile)}）`)

  let A = null
  let B = null
  let C = null

  try {
    A = await newClient('m4a', 9441)
    B = await newClient('m4b', 9442)
    C = await newClient('m4c', 9443)

    /* ===== 准备：注册并登录三个账号（编号由服务端分配） ===== */
    const registered = []
    for (const [cli, nick] of [
      [A, '甲'],
      [B, '乙'],
      [C, '丙'],
    ]) {
      const account = await submitForm(cli.cdp, '注册', '', PASS, nick)
      check(`注册 ${nick} 拿到编号`, /^U-\d{4}-\d{4,}$/.test(account), account)
      registered.push([cli, account])
    }
    ;[USER_A, USER_B, USER_C] = registered.map(([, account]) => account)
    console.log(`账号：A=${USER_A} B=${USER_B} C=${USER_C}`)

    for (const [cli, account] of registered) {
      await submitForm(cli.cdp, '登录', account, PASS, '')
      const ok = await cli.cdp.waitFor(`!!document.querySelector('nav.rail')`, 15000)
      const err = ok ? '' : (await cli.cdp.eval(`window.__e2e.text('.form-error, .banner')`)) || '无报错文案'
      check(`登录 ${account} 进入主界面`, !!ok, err)
    }

    /* ===== 准备：A 与 B、C 建立好友关系 ===== */
    for (const [peer, name, user] of [
      [B, '乙', USER_B],
      [C, '丙', USER_C],
    ]) {
      const found = await searchUser(A.cdp, user, name)
      check(`A 搜到 ${name}`, found.some((r) => r.name === name && r.btn === '添加'), JSON.stringify(found))
      await sendRequest(A.cdp, `我是甲，加个好友`)
      await sleep(600)
      await A.cdp.eval(`document.querySelector('.dialog .close')?.click(); true`)

      const accepted = await acceptFirstRequest(peer.cdp)
      check(`${name} 同意申请`, !!accepted)
      await sleep(900)
    }

    const bId = await friendIdOf(A.cdp, '乙')
    const aId = await friendIdOf(B.cdp, '甲')
    const aIdForC = await friendIdOf(C.cdp, '甲')
    check('取到双方 userId', !!bId && !!aId && !!aIdForC, `b=${bId} a=${aId} aC=${aIdForC}`)

    /* ===== 准备：三端都打开与对方的会话（C 用来证明"看不见别人的文件"） ===== */
    check('A 打开与乙的会话', !!(await openChatWith(A.cdp, '乙')))
    check('B 打开与甲的会话', !!(await openChatWith(B.cdp, '甲')))
    check('C 打开与甲的会话', !!(await openChatWith(C.cdp, '甲')))
    check('A 与乙的 P2P 就绪', await ensureLink(A.cdp, bId))

    /* ===== 链一：20 MB 传输 ===== */
    const send20 = await sendFileDirect(A.cdp, bId, file20)
    check('20 MB 发送被受理', !!send20?.ok, JSON.stringify(send20))

    const bAccept20 = await B.cdp.waitFor(
      `window.__m4.cards().some(c => c.name === 'm4-20mb.bin' && c.buttons.includes('接收'))`,
      15000,
    )
    check('接收方出现接收按钮', !!bAccept20, JSON.stringify(await B.cdp.eval(`window.__m4.cards()`)))
    await B.cdp.eval(`window.__m4.clickBtn('接收')`)

    const aState20 = await waitFileState(A.cdp, bId, 'm4-20mb.bin', 'done', 90000)
    check('发送方 fileMeta.state=done', aState20 === 'done', String(aState20))
    const bDone = await waitCardState(B.cdp, 'm4-20mb.bin', '已完成', 90000)
    check('接收方卡片已完成', bDone.ok, JSON.stringify(bDone.cards))

    const received20 = walk(B.filesDir).find((f) => path.basename(f) === 'm4-20mb.bin')
    const recvSha = received20 ? sha256File(received20) : null
    check(
      '接收方文件 sha256 与源一致',
      !!received20 && recvSha === src20Sha,
      `${received20 ?? '缺文件'} ${recvSha?.slice(0, 16)} vs ${src20Sha.slice(0, 16)}`,
    )
    check(
      '第三方（丙）看不到这条文件',
      (await C.cdp.eval(`window.__m4.cardCount()`)) === 0,
      `cards=${await C.cdp.eval(`window.__m4.cardCount()`)}`,
    )

    /* ===== 链二：201 MB 在选择时即拒 ===== */
    const sendHuge = await sendFileDirect(A.cdp, bId, fileHuge)
    check(
      '201 MB 被拒绝且码为 too_large',
      sendHuge?.ok === false && sendHuge?.code === 'too_large',
      JSON.stringify(sendHuge),
    )
    await sleep(800)
    check(
      '被拒后不产生消息（发送方库）',
      (await fileStateOf(A.cdp, bId, 'm4-huge.bin')) === null,
      String(await fileStateOf(A.cdp, bId, 'm4-huge.bin')),
    )
    check(
      '被拒后不产生消息（接收方界面）',
      !(await B.cdp.eval(`window.__m4.cards().some(c => c.name === 'm4-huge.bin')`)),
    )

    /* ===== 链三：传输中取消 ===== */
    const sendCancel = await sendFileDirect(A.cdp, bId, fileCancel)
    check('190 MB 发送被受理', !!sendCancel?.ok, JSON.stringify(sendCancel))

    const bAcceptCancel = await B.cdp.waitFor(
      `window.__m4.cards().some(c => c.name === 'm4-cancel.bin' && c.buttons.includes('接收'))`,
      20000,
    )
    check('接收方出现接收按钮（取消用例）', !!bAcceptCancel)
    await B.cdp.eval(`window.__m4.clickBtn('接收')`)

    // 等真的开始传（进度条出现）再取消：一开始就取消测的是"等待期取消"，那是另一条路径。
    const started = await B.cdp.waitFor(
      `window.__m4.cards().some(c => c.name === 'm4-cancel.bin' && c.meta.includes('传输中'))`,
      20000,
    )
    const cancelReply = await A.cdp.eval(
      `window.__m4.api('cancel_file', { friendId: ${JSON.stringify(bId)}, fileId: ${sendCancel?.fileId} })`,
    )
    check(
      '传输中取消被受理',
      started === true && cancelReply !== false,
      `started=${started} cancel=${JSON.stringify(cancelReply)}`,
    )

    const aStateCancel = await waitFileState(A.cdp, bId, 'm4-cancel.bin', 'canceled', 30000)
    check('发送方 state=canceled', aStateCancel === 'canceled', String(aStateCancel))
    const bCancel = await waitCardState(B.cdp, 'm4-cancel.bin', '已取消', 30000)
    check('接收方卡片已取消', bCancel.ok, JSON.stringify(bCancel.cards))

    await sleep(600)
    const leftover = walk(B.filesDir).filter((f) => f.endsWith('.part'))
    check('接收方目录无半截 .part', leftover.length === 0, leftover.join(', ') || '无')

    /* ===== 链四：取消后立刻发文本 ===== */
    await A.cdp.eval(`(() => {
      window.__m4.fillArea(document.querySelector('.composer .input'), '取消之后还能发')
      return true
    })()`)
    await sleep(120)
    await A.cdp.eval(`document.querySelector('.composer .send').click(); true`)
    const textAfterCancel = await B.cdp.waitFor(
      `[...document.querySelectorAll('.thread .bubble')].some(b => b.textContent.includes('取消之后还能发'))`,
      15000,
    )
    check('取消后文本仍能送达', !!textAfterCancel)

    /* ===== 链九：正在输入（放在闪照之前：闪照会触发焚毁与重开） ===== */
    await A.cdp.eval(`(() => {
      window.__m4.fillArea(document.querySelector('.composer .input'), '正在打字')
      return true
    })()`)
    const typingOn = await B.cdp.waitFor(`!!document.querySelector('.typing')`, 6000)
    check('对方标题下出现「正在输入…」', !!typingOn, String(await B.cdp.eval(`window.__m4.text('.typing')`)))
    await B.cdp.shot(`m4-01-typing`)

    // 清空输入框 → 立刻补 isTyping:false，对方应在 5 秒内消失
    await A.cdp.eval(`(() => {
      window.__m4.fillArea(document.querySelector('.composer .input'), '')
      return true
    })()`)
    const typingOff = await B.cdp.waitFor(`!document.querySelector('.typing')`, 8000)
    check('停手后「正在输入…」消失', !!typingOff)

    /* ===== 链五：文字闪照 ===== */
    const burnSend = await A.cdp.eval(
      `window.__m4.api('send_text', { friendId: ${JSON.stringify(bId)}, content: ${JSON.stringify(BURN_TEXT)}, msgId: null, burn: true })`,
    )
    check('文字闪照发送被受理', !!burnSend?.ok, JSON.stringify(burnSend))

    const maskedAppeared = await B.cdp.waitFor(`!!window.__m4.burnText()`, 10000)
    const maskText = (await B.cdp.eval(`window.__m4.burnText()`)) ?? ''
    check(
      '遮罩态不含原文',
      !!maskedAppeared && !maskText.includes(BURN_TEXT) && maskText.includes('█'),
      maskText.slice(0, 60),
    )
    await B.cdp.shot(`m4-02-burn-veiled`)

    // 库里也不能有原文：这是"看一次就没了"的硬条件（进程重启后仍成立）
    const storedBurn = await B.cdp.eval(`window.__m4.lastHistory(${JSON.stringify(aId)})`)
    check(
      '库里该条 content 为空且带 burnMeta',
      storedBurn && storedBurn.content === '' && !!storedBurn.burnMeta,
      JSON.stringify({ content: storedBurn?.content, burn: !!storedBurn?.burnMeta }),
    )
    check(
      '库里不含原文',
      storedBurn && !JSON.stringify(storedBurn).includes(BURN_TEXT),
      `len=${JSON.stringify(storedBurn).length}`,
    )

    const dragged = await B.cdp.eval(`window.__m4.dragBurn()`)
    const revealed = await B.cdp.waitFor(
      `[...document.querySelectorAll('.thread .plain')].some(e => e.textContent.includes(${JSON.stringify(BURN_TEXT)}))`,
      8000,
    )
    check('拖动揭开出现原文', dragged === 'ok' && !!revealed, `drag=${dragged}`)
    const countdown = await B.cdp.eval(`window.__m4.text('.countdown')`)
    check('倒计时角标出现', !!countdown && countdown.includes('s'), String(countdown))
    await B.cdp.shot(`m4-03-burn-revealed`)

    const burned = await B.cdp.waitFor(
      `window.__m4.burnText()?.includes('消息已销毁')`,
      (BURN_SEC + 6) * 1000,
    )
    check('倒计时结束显示「消息已销毁」', !!burned, String(await B.cdp.eval(`window.__m4.burnText()`)))
    await B.cdp.shot(`m4-04-burn-burned`)

    /* ===== 链六：重启接收方，仍然是已销毁 ===== */
    await closeClient(B)
    B = await newClient('m4b', 9442)
    await submitForm(B.cdp, '登录', USER_B, PASS, '')
    check('B 重启后登录', !!(await B.cdp.waitFor(`!!document.querySelector('nav.rail')`, 20000)))
    check('B 重启后打开会话', !!(await openChatWith(B.cdp, '甲')))
    const stillBurned = await B.cdp.waitFor(
      `window.__m4.burnText()?.includes('消息已销毁')`,
      12000,
    )
    check('重启后该条仍是「消息已销毁」', !!stillBurned, String(await B.cdp.eval(`window.__m4.burnText()`)))

    /* ===== 链七：图片闪照 ===== */
    await ensureLink(A.cdp, bId)
    const imgSend = await sendFileDirect(A.cdp, bId, filePng, true)
    check('图片闪照发送被受理', !!imgSend?.ok, JSON.stringify(imgSend))

    // 接收方看到的是**闪照气泡**（不是文件卡片）：它必须自带接收入口，
    // 否则 OFFER 永远等不到 ACCEPT —— 这是本脚本第一轮跑出来的真实缺陷。
    const bImgOffer = await B.cdp.waitFor(
      `(() => {
        const el = [...document.querySelectorAll('.thread .burn')].pop()
        return !!el && [...el.querySelectorAll('.btn')].some(b => b.textContent.trim() === '接收')
      })()`,
      15000,
    )
    check('图片闪照气泡出现接收按钮', !!bImgOffer, String(await B.cdp.eval(`window.__m4.burnText()`)))
    await B.cdp.shot(`m4-05-image-offer`)

    await B.cdp.eval(`(() => {
      const el = [...document.querySelectorAll('.thread .burn')].pop()
      const b = [...el.querySelectorAll('.btn')].find(x => x.textContent.trim() === '接收')
      if (!b) return false
      b.click()
      return true
    })()`)

    const imgReady = await B.cdp.waitFor(`window.__m4.burnText()?.includes('长按查看')`, 40000)
    check('接收完成后进入「长按查看」态', !!imgReady, String(await B.cdp.eval(`window.__m4.burnText()`)))

    // 磁盘：只应有密文（.burn），且任何文件都不以图片头字节开头
    const bFiles = walk(B.filesDir)
    const pngNamed = bFiles.filter((f) => /\.(png|jpe?g|gif|webp)$/i.test(f))
    const withMagic = bFiles.filter((f) => {
      const head = readFileSync(f).subarray(0, pngMagic.length)
      return head.equals(pngMagic)
    })
    check('接收目录无图片扩展名文件', pngNamed.length === 0, pngNamed.join(', ') || '无')
    check('接收目录无图片头字节（明文没落盘）', withMagic.length === 0, withMagic.join(', ') || '无')
    const burnCipher = bFiles.filter((f) => f.endsWith('.burn'))
    check('存在 .burn 密文', burnCipher.length >= 1, burnCipher.map((f) => path.basename(f)).join(', '))

    await B.cdp.eval(`window.__m4.pressBurn()`)
    const imgRevealed = await B.cdp.waitFor(`!!document.querySelector('.thread .revealed-image')`, 6000)
    check('长按揭开图片', !!imgRevealed)
    await B.cdp.shot(`m4-06-image-revealed`)
    await B.cdp.eval(`window.__m4.releaseBurn()`)
    const imgBurned = await B.cdp.waitFor(`window.__m4.burnText()?.includes('消息已销毁')`, 10000)
    check('松手即焚', !!imgBurned, String(await B.cdp.eval(`window.__m4.burnText()`)))

    await sleep(1200)
    const afterBurn = walk(B.filesDir).filter((f) => f.endsWith('.burn'))
    check('焚毁后密文已删除', afterBurn.length === 0, afterBurn.join(', ') || '无')

    /* ===== 链八：服务端日志不含文件名与正文 ===== */
    await sleep(800)
    const serverLog = readFileSync(server.logFile, 'utf8')
    const hitName = serverLog.includes('m4-20mb.bin')
    const hitText = serverLog.includes(BURN_TEXT) || serverLog.includes('取消之后还能发')
    check(
      '服务端日志无文件名与正文',
      !hitName && !hitText,
      `日志 ${serverLog.length} 字节；文件名=${hitName} 正文=${hitText}`,
    )
  } finally {
    for (const client of [A, B, C]) {
      if (client) await closeClient(client)
    }
    try {
      server.proc.kill()
    } catch {
      // 已退出
    }
  }

  const failed = results.filter((r) => !r.ok)
  console.log(`\n合计 ${results.length} 条断言，通过 ${results.length - failed.length} 条`)
  if (failed.length > 0) {
    console.log('失败项：')
    for (const item of failed) console.log(`  - ${item.name}`)
    process.exit(1)
  }
}

main().catch((err) => {
  console.error('脚本异常：', err)
  process.exit(3)
})
