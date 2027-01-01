/**
 * M5 失败路径三端验收（T5.2，可重复执行）。
 *
 * M4 的脚本证明"正着走能走通"；本脚本证明**走不通的路会体面地走不通**——
 * 每条失败路径都要有明确的拒绝反馈，且不产生脏数据（半截文件、幽灵消息、脏库记录）。
 *
 *   链一 账号失败：未注册登录被拒 → 错密码被拒 → 正确密码登录（对照）
 *   链二 好友失败：搜未注册用户为空 → 加自己被拒 → 留言超 100 字被拒（本地校验）
 *        → 已是好友再申请被拒（正常申请与同意夹在中间，证明"重复"是真的重复）
 *   链三 超长消息：4001 字符在客户端就拒（too_long，不产生网络帧，双方库里无此消息）
 *   链四 文件校验失败：发送受理后**中途覆写源文件** → 接收方全量校验不一致
 *        → 双方卡片失败态、接收目录无完整文件无 .part
 *   链五 帧级边界：伪造 body_len > 8 MiB 的头 → 服务端断开；ver=2 → 断开；
 *        对照：合法 PING 能收到 PONG（证明前两条是"针对性拒绝"，不是端口坏了）
 *
 * 用法（Windows，Node ≥ 22 自带 WebSocket）：
 *   1. mongod 在跑（本脚本自己起服务端）
 *   2. cd client && npx tauri build --debug --no-bundle   （若 target/debug 已有新 exe 可跳过）
 *   3. node scripts/e2e-m5-failpaths.mjs
 *
 * 日志落在 `.screenshots/`（已 gitignore）。退出码 0 = 全部通过。
 */
import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import {
  closeSync,
  existsSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  writeFileSync,
} from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import tls from 'node:tls'

const ROOT = path.resolve(import.meta.dirname, '..')
const EXE = process.env.PEERLINE_EXE ?? path.join(ROOT, 'target', 'debug', 'peerline-client.exe')
const SHOT_DIR = path.join(ROOT, '.screenshots')

const SERVER_BIND = process.env.PEERLINE_M5_BIND ?? '127.0.0.1:9200'
const SERVER_ADDR = SERVER_BIND
const SERVER_PORT = Number(SERVER_BIND.split(':').pop())

const STAMP = new Date().toISOString().replace(/[-:T]/g, '').slice(0, 14)
// 账号编号由服务端分配（protocol §3.3）：注册后才拿得到，这里只留空变量。
let USER_A = ''
let USER_B = ''
const PASS = 'Passw0rd!2026'
const NICK_A = '甲'
const NICK_B = '乙'

/** 20 MB：覆写用例的体量——小到传得快、大到块数够多，时序上从容。 */
const TAMPER_BYTES = 20 * 1024 * 1024

const WORK = path.join(os.tmpdir(), `peerline-m5-${STAMP}`)

const results = []
function check(name, ok, detail = '') {
  results.push({ name, ok })
  console.log(`${ok ? '[PASS]' : '[FAIL]'} ${name}${detail ? `  -> ${detail}` : ''}`)
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

function sha256File(file) {
  const hash = createHash('sha256')
  hash.update(readFileSync(file, { flag: 'r' }))
  return hash.digest('hex')
}

function makeFile(file, bytes, fill = 0x5a) {
  mkdirSync(path.dirname(file), { recursive: true })
  writeFileSync(file, Buffer.alloc(bytes, fill))
}

/** 覆写源文件：同一大小、不同内容，让"已声明的 sha256"与"实际读到的块"必然不一致。 */
function overwriteFile(file, bytes) {
  writeFileSync(file, Buffer.alloc(bytes, 0x33))
}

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
  const logFile = path.join(SHOT_DIR, `server-m5-${STAMP}.log`)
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
/* 帧级边界（TLS 裸帧，不经过客户端）                                            */
/*                                                                            */
/* 服务端控制通道是 SslStream：裸 TCP 字节根本到不了帧解码器（TLS 握手就挡了）。   */
/* 所以这里的"伪造帧"必须套在真实 TLS 会话里发——自签证书服务端不校验来源，        */
/* Node 侧 rejectUnauthorized:false 即可建立会话。                              */
/* ========================================================================== */

/** 8 字节大端头：len:u32 / ver:u8 / type:u8 / flags:u16（protocol §2）。 */
function frameHeader(len, ver, type) {
  const h = Buffer.alloc(8)
  h.writeUInt32BE(len, 0)
  h.writeUInt8(ver, 4)
  h.writeUInt8(type, 5)
  h.writeUInt16BE(0, 6)
  return h
}

function tlsSession() {
  return tls.connect({
    host: '127.0.0.1',
    port: SERVER_PORT,
    rejectUnauthorized: false, // 服务端证书自签；这里测帧边界，不做指纹 pinning
  })
}

/** 在 TLS 会话里发一个头，看服务端是否在时限内断开（协议：超限/版本不符 → 关连接）。 */
function serverCloses(header, ms = 3000) {
  return new Promise((resolve, reject) => {
    const socket = tlsSession()
    let closed = false
    const finish = (value) => {
      socket.destroy()
      resolve(value)
    }
    socket.once('close', () => {
      closed = true
      finish(true)
    })
    socket.once('error', (err) => reject(err))
    socket.once('secureConnect', () => socket.write(header))
    setTimeout(() => finish(false), ms)
  })
}

/** 对照：合法 PING(18) 应收到 PONG(19) 的头（PING 允许在登录前发，Session 的闸门放行）。 */
function pingGetsPong(ms = 3000) {
  return new Promise((resolve, reject) => {
    const socket = tlsSession()
    const finish = (value) => {
      socket.destroy()
      resolve(value)
    }
    socket.once('error', (err) => reject(err))
    socket.once('secureConnect', () => socket.write(frameHeader(0, 1, 18)))
    socket.once('data', (buf) => {
      // 回包头第 5 字节是 type
      finish(buf.length >= 6 && buf[5] === 19)
    })
    setTimeout(() => finish(false), ms)
  })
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
}

/** 失败路径版的页面工具：只需要表单、错误提示、搜索与按钮。 */
const HELPERS = `
window.__m5 = {
  api(method, args) { return window.__TAURI_INTERNALS__.invoke(method, args) },
  fill(el, v) {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set
    setter.call(el, v)
    el.dispatchEvent(new Event('input', { bubbles: true }))
    el.dispatchEvent(new Event('change', { bubbles: true }))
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
  /** 登录页的表单级错误（服务端拒绝）与字段级错误。 */
  formError() { return window.__m5.text('.form-error') },
  fieldErrors() {
    return [...document.querySelectorAll('.field-error')].map((e) => e.textContent.trim())
  },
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
  /** 加好友弹层的错误行（服务端 1007/1005、本地 100 字校验都落在这）。 */
  dialogError() { return window.__m5.text('.dialog .error') },
  /** 自己的 userId：登录后 auth store 里就有（设置页同源）。 */
  ownId() {
    const pinia = document.querySelector('#app')?.__vue_app__?.config?.globalProperties?.$pinia
    return pinia?.state?.value?.auth?.userId ?? null
  },
  /**
   * 登录状态机快照：判断"这一轮登录结果落定了没有"只看 store，不看 DOM。
   *
   * DOM 的 .form-error 会滞后（store 清空 loginError 后要等 nextTick 才更新），
   * 拿它当等待条件会读到上一轮的残留而提前返回。
   */
  authState() {
    const pinia = document.querySelector('#app')?.__vue_app__?.config?.globalProperties?.$pinia
    const a = pinia?.state?.value?.auth
    if (!a) return null
    return {
      phase: a.phase ?? null,
      submitting: !!a.loginSubmitting,
      pending: !!a.loginPending,
      error: a.loginError?.code ?? null,
    }
  },
  cards() {
    return [...document.querySelectorAll('.thread .card')].map((c) => ({
      name: c.querySelector('.name')?.textContent.trim() ?? '',
      meta: c.querySelector('.meta')?.textContent.trim() ?? '',
      buttons: [...c.querySelectorAll('.actions .btn')].map((b) => b.textContent.trim()),
    }))
  },
  async history(friendId) {
    const reply = await window.__m5.api('history', { friendId, before: null, limit: 50 })
    return reply?.items ?? []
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
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --no-sandbox`,
      PEERLINE_PROFILE: tag,
      // 落盘重定向到临时区：「接收目录里有没有残留」才是可断言的命题，也不污染真实数据
      PEERLINE_FILES_DIR: filesDir,
    },
    stdio: ['ignore', log, log],
  })
  return { proc, logFile }
}

async function newClient(tag, port) {
  const filesDir = path.join(WORK, `files-${tag}`)
  const { proc, logFile } = launch(tag, port, filesDir)
  const cdp = new Cdp(port, tag)
  await cdp.connect()
  await cdp.waitFor(`document.readyState === 'complete' && !!document.querySelector('.card')`, 30000)
  await cdp.eval(HELPERS)
  return { cdp, proc, logFile, filesDir, tag, port }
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
      const H = window.__m5
      H.fill(H.byLabel('服务端地址'), ${JSON.stringify(SERVER_ADDR)})
      H.fill(H.byLabel('密码'), ${JSON.stringify(password)})
      H.fill(H.byLabel('确认密码'), ${JSON.stringify(password)})
      H.fill(H.byLabel('昵称'), ${JSON.stringify(nickname)})
      return true
    })()`)
    await sleep(150)
    await cdp.eval(`document.querySelector('form.form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); true`)
    const assigned = await cdp.waitFor(`window.__m5.text('.banner code.account')`, 15000)
    if (!assigned) {
      const why = await cdp.eval(`window.__m5.text('.banner, .form-error, .field-error')`)
      throw new Error(`[${cdp.tag}] 注册后没拿到账号编号：${why}`)
    }
    return assigned
  }

  await cdp.eval(`(() => {
    const H = window.__m5
    H.fill(H.byLabel('服务端地址'), ${JSON.stringify(SERVER_ADDR)})
    H.fill(H.byLabel('账号编号'), ${JSON.stringify(account)})
    H.fill(H.byLabel('密码'), ${JSON.stringify(password)})
    return true
  })()`)
  await sleep(150)
  await cdp.eval(`document.querySelector('form.form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); true`)
  return account
}

/**
 * 等登录页出现表单级错误并返回文案。
 *
 * 必须等**这一轮**的结果在 store 里落定（命令已返回 + 事件已到达），不能只等 DOM 文本：
 * `login()` 开头清空 `loginError` 后 DOM 要等 nextTick 才更新，只看 `.form-error`
 * 会读到上一轮的残留而提前返回，紧接着的下一次提交就落在命令在途窗口里被忽略。
 */
async function waitFormError(cdp, ms = 8000) {
  const settled = await cdp.waitFor(
    `(() => { const s = window.__m5.authState(); return !!s && s.submitting === false && s.pending === false && !!s.error })()`,
    ms,
  )
  if (!settled) return null
  // store 落定后 DOM 还要过一个 tick，再等一下文案。
  return (await cdp.waitFor(`window.__m5.formError()`, 3000)) ?? null
}

/** 打开加好友弹层并搜索；返回结果列表。目标没等到时带快照抛错，别让错误往后传。 */
async function searchUser(cdp, username, expectName, ms = 10000) {
  // 上一次搜索可能把弹层留在屏幕上：先关干净再开，避免 fill 进一个旧弹层
  await cdp.eval(`document.querySelector('.dialog .close')?.click(); true`)
  await sleep(200)
  await cdp.eval(`window.__m5.nav('联系人').click(); true`)
  await sleep(300)
  await cdp.eval(`document.querySelector('.contacts .compose').click(); true`)
  await cdp.waitFor(`!!document.querySelector('.dialog')`, 5000)
  await cdp.eval(`(() => {
    window.__m5.fill(document.querySelector('.dialog .search input'), ${JSON.stringify(username)})
    return true
  })()`)
  if (expectName) {
    const got = await cdp.waitFor(
      `window.__m5.results().some(r => r.name === ${JSON.stringify(expectName)})`,
      ms,
    )
    if (!got) {
      throw new Error(
        `[${cdp.tag}] 搜索 ${username} 没等到「${expectName}」，实际结果：${JSON.stringify(await cdp.eval(`window.__m5.results()`))}`,
      )
    }
  }
  return cdp.eval(`window.__m5.results()`)
}

async function sendRequest(cdp, note) {
  const opened = await cdp.eval(`window.__m5.clickBtn('添加')`)
  if (!opened) throw new Error(`[${cdp.tag}] 找不到可点的「添加」按钮`)
  await cdp.waitFor(`!!document.querySelector('.compose-note input')`, 5000)
  if (note) {
    await cdp.eval(`(() => {
      window.__m5.fill(document.querySelector('.compose-note input'), ${JSON.stringify(note)})
      return true
    })()`)
  }
  await cdp.eval(`window.__m5.clickBtn('发送')`)
}

async function acceptFirstRequest(cdp) {
  await cdp.eval(`window.__m5.nav('联系人').click(); true`)
  await sleep(400)
  await cdp.eval(`document.querySelector('.contacts .entry').click(); true`)
  const appeared = await cdp.waitFor(`document.querySelectorAll('.contacts .request').length > 0`, 8000)
  if (!appeared) return false
  await cdp.eval(`window.__m5.clickBtn('同意')`)
  await cdp.waitFor(`document.querySelectorAll('.contacts .request').length === 0`, 8000)
  await cdp.eval(`document.querySelector('.contacts .back')?.click(); true`)
  return true
}

/** 从联系人点某位好友，切回消息栏并打开会话（链四里 B 要看着卡片点「接收」）。 */
async function openChatWith(cdp, name) {
  await cdp.eval(`window.__m5.nav('联系人').click(); true`)
  await cdp.waitFor(`window.__m5.rows().length > 0`, 8000)
  const clicked = await cdp.eval(`window.__m5.openWith(${JSON.stringify(name)})`)
  if (!clicked) return false
  return cdp.waitFor(
    `!!document.querySelector('.sessions') && window.__m5.text('.head-name') === ${JSON.stringify(name)}`,
    8000,
  )
}

async function friendIdOf(cdp, nickname) {
  const reply = await cdp.eval(`window.__m5.api('friend_list')`)
  const hit = (reply?.items ?? []).find((item) => item.nickname === nickname)
  return hit?.userId ?? null
}

/** 确保 P2P 连接可用（`send_file` 的前置条件）；已在线时是幂等的。 */
async function ensureLink(cdp, friendId) {
  for (let i = 0; i < 15; i += 1) {
    const reply = await cdp.eval(
      `window.__m5.api('p2p_ensure_session', { friendId: ${JSON.stringify(friendId)} })`,
    )
    if (reply?.ok) return true
    // 双端同时发起会有一端被判负：再调一次就走到"已在线"分支。
    await sleep(400)
  }
  return false
}

/** 直调发送命令（绕开原生文件对话框，与 M4 脚本同一惯例）。 */
async function sendFileDirect(cdp, friendId, file) {
  return cdp.eval(
    `window.__m5.api('send_file', { friendId: ${JSON.stringify(friendId)}, path: ${JSON.stringify(file)}, burn: false })`,
  )
}

async function historyOf(cdp, friendId) {
  return (await cdp.eval(`window.__m5.history(${JSON.stringify(friendId)})`)) ?? []
}

async function fileStateOf(cdp, friendId, name) {
  const items = await historyOf(cdp, friendId)
  const hit = items.find((m) => m.fileMeta?.name === name)
  return hit?.fileMeta?.state ?? null
}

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

/* ========================================================================== */
/* 主流程                                                                      */
/* ========================================================================== */

async function main() {
  let server = null
  let A = null
  let B = null
  const tampered = path.join(WORK, 'src', 'm5-tamper.bin')

  try {
    server = await startServer()
    console.log(`服务端已监听 ${SERVER_BIND}（日志 ${server.logFile}）`)

    /* ===== 链一：账号失败路径 ===== */
    A = await newClient('a', 9601)

    // 未注册账号：服务端明确拒绝，且错误落在表单级错误行里。
    // 编号必须是合法形态（四位年 + 五位以上序号），否则本地校验先拦，
    // 测的就不是"服务端拒绝未注册者"了。
    await submitForm(A.cdp, '登录', '2026999999', 'Whatever123', null)
    const unknownErr = await waitFormError(A.cdp, 15000)
    check(
      '未注册账号登录被拒（有错误提示）',
      !!unknownErr && unknownErr.length > 0,
      unknownErr ?? '(无提示)',
    )

    // 注册 A，随后用错密码登录（切 tab 会清掉上一条表单级错误，提示不会互相污染）
    USER_A = await submitForm(A.cdp, '注册', '', PASS, NICK_A)
    await sleep(1500)
    await submitForm(A.cdp, '登录', USER_A, 'WrongPass999', null)
    const badErr = await waitFormError(A.cdp)
    check(
      '错密码登录被拒（有错误提示）',
      !!badErr && badErr.length > 0,
      badErr ?? '(无提示)',
    )

    // 对照组：正确密码能进主界面（证明上面两条是"针对性拒绝"）
    await submitForm(A.cdp, '登录', USER_A, PASS, null)
    const aLanded = await A.cdp.waitFor(`!!window.__m5.nav('联系人')`, 15000)
    check('正确密码登录成功（对照）', !!aLanded)

    /* ===== 链二：好友失败路径 ===== */
    B = await newClient('b', 9602)
    USER_B = await submitForm(B.cdp, '注册', '', PASS, NICK_B)
    await sleep(1200)
    await submitForm(B.cdp, '登录', USER_B, PASS, null)
    const bLanded = await B.cdp.waitFor(`!!window.__m5.nav('联系人')`, 15000)
    check('B 注册并登录', !!bLanded)

    // 搜未注册用户：结果为空，且不报错
    const empty = await searchUser(A.cdp, '2026999999', null)
    check('搜未注册用户结果为空', Array.isArray(empty) && empty.length === 0, JSON.stringify(empty))

    // 搜自己：服务端结果**永远排除自己**（FR-F1），UI 层的防呆是"根本搜不到自己"
    const self = await searchUser(A.cdp, USER_A, null)
    check('搜自己结果为空（UI 不给加自己的入口）', Array.isArray(self) && self.length === 0, JSON.stringify(self))

    // 兜底：绕过 UI 直调 friend_add 传自己的 userId，服务端 1007 必须接住
    const ownId = await A.cdp.eval(`window.__m5.ownId()`)
    check('能取到自己的 userId（前置）', !!ownId, String(ownId))
    const selfReply = await A.cdp.eval(`(async () => {
      const id = window.__m5.ownId()
      return window.__m5.api('friend_add', { toUserId: id, message: '加自己试试' })
    })()`)
    check(
      '直调 friend_add 加自己被服务端拒绝（1007 兜底）',
      selfReply?.ok === false && String(selfReply?.message ?? '').includes('自己'),
      JSON.stringify(selfReply),
    )

    // 留言超 100 字：本地校验，请求根本不发出去
    await searchUser(A.cdp, USER_B, NICK_B)
    await sendRequest(A.cdp, '长'.repeat(120))
    const noteErr = await A.cdp.waitFor(`window.__m5.dialogError()`, 5000)
    check(
      '验证留言超 100 字被拒（本地校验）',
      !!noteErr && noteErr.includes('100'),
      noteErr ?? '(无提示)',
    )

    // 正常申请 + B 同意（后续链的前置）。弹层重开一次：上一步的留言校验失败
    // 会把弹层停在留言态（addingId 未重置），「添加」按钮已经不在了。
    await searchUser(A.cdp, USER_B, NICK_B)
    await sendRequest(A.cdp, '正常申请')
    await sleep(800)
    const accepted = await acceptFirstRequest(B.cdp)
    await sleep(600)
    check('正常申请与同意成功（前置）', accepted === true)

    // 重复申请：UI 层——已是好友的搜索结果按钮直接变成禁用的「已是好友」。
    // B 端同意的落库与 A 端看到"已是好友"之间有秒级窗口，轮询等它到位。
    let rel = null
    for (let i = 0; i < 12; i += 1) {
      rel = await searchUser(A.cdp, USER_B, NICK_B)
      if (rel.length === 1 && rel[0].btn === '已是好友') break
      await sleep(500)
    }
    check(
      '已是好友的搜索结果不再提供「添加」入口',
      rel?.length === 1 && rel[0].btn === '已是好友',
      JSON.stringify(rel),
    )

    // 兜底：绕过 UI 直调 friend_add，服务端 1005 必须接住
    const bIdDup = await friendIdOf(A.cdp, NICK_B)
    const dupReply = await A.cdp.eval(
      `window.__m5.api('friend_add', { toUserId: ${JSON.stringify(bIdDup)}, message: '再申请一次' })`,
    )
    check(
      '直调 friend_add 重复申请被服务端拒绝（1005）',
      dupReply?.ok === false && Number(dupReply?.code) === 1005,
      JSON.stringify(dupReply),
    )

    /* ===== 链三：超长消息 ===== */
    const bId = await friendIdOf(A.cdp, NICK_B)
    check('取到双方 userId', !!bId, `b=${bId}`)

    // 双方各自打开会话：链三看库，链四的 B 要看着卡片点「接收」
    const aOpened = await openChatWith(A.cdp, NICK_B)
    const bOpened = await openChatWith(B.cdp, NICK_A)
    check('双方会话均已打开（前置）', !!aOpened && !!bOpened)

    const beforeA = (await historyOf(A.cdp, bId)).length
    const beforeB = (await historyOf(B.cdp, await friendIdOf(B.cdp, NICK_A))).length
    const longText = '超'.repeat(4001)
    const reply = await A.cdp.eval(
      `window.__m5.api('send_text', { friendId: ${JSON.stringify(bId)}, content: ${JSON.stringify(longText)} })`,
    )
    check(
      '4001 字符被客户端本地拒绝（too_long）',
      reply?.ok === false && String(reply?.code ?? '').includes('too_long'),
      JSON.stringify(reply),
    )
    await sleep(1000)
    const afterA = (await historyOf(A.cdp, bId)).length
    const afterB = (await historyOf(B.cdp, await friendIdOf(B.cdp, NICK_A))).length
    check(
      '被拒消息两侧库里都不存在',
      afterA === beforeA && afterB === beforeB,
      `A ${beforeA}->${afterA}，B ${beforeB}->${afterB}`,
    )

    /* ===== 链四：文件校验失败（中途覆写源文件） ===== */
    check('A 与乙的 P2P 就绪（send_file 前置）', await ensureLink(A.cdp, bId))
    makeFile(tampered, TAMPER_BYTES, 0x5a)
    const send = await sendFileDirect(A.cdp, bId, tampered)
    check(
      '20 MB 发送被受理（OFFER 已带原始 sha256）',
      send?.ok === true,
      JSON.stringify(send),
    )

    // 受理即覆写：sha256 在受理时算好（session.rs），块是 ACCEPT 之后才从磁盘读的，
    // 所以这时改内容必然造成"声明的哈希 ≠ 实际内容"。
    overwriteFile(tampered, TAMPER_BYTES)

    const bAccept = await B.cdp.waitFor(
      `window.__m5.cards().some(c => c.name === 'm5-tamper.bin' && c.buttons.includes('接收'))`,
      20000,
    )
    check('接收方出现接收按钮', !!bAccept, JSON.stringify(await B.cdp.eval(`window.__m5.cards()`)))
    const clickedAccept = await B.cdp.eval(`window.__m5.clickBtn('接收'); true`)
    check('接收方点了接收（块开始流动）', clickedAccept === true)

    // 发送方：对端回 FILE_ERROR{sha256_mismatch} → 状态 failed
    const aState = await waitFileState(A.cdp, bId, 'm5-tamper.bin', 'failed', 60000)
    check('发送方 state=failed', aState === 'failed', String(aState))

    // 接收方：.part 已清理、无完整文件转正
    await sleep(1500)
    const bFiles = walk(B.filesDir)
    const residue = bFiles.filter((f) => f.endsWith('.part') || f.endsWith('m5-tamper.bin'))
    check('接收目录无完整文件也无 .part 残留', residue.length === 0, residue.join(', ') || '无')
    const bId2 = await friendIdOf(B.cdp, NICK_A)
    const bState = await fileStateOf(B.cdp, bId2, 'm5-tamper.bin')
    check(
      '接收方该条也不是 done（不假装收到）',
      bState !== 'done',
      String(bState),
    )

    /* ===== 链五：帧级边界 ===== */
    const oversizeClosed = await serverCloses(frameHeader(9 * 1024 * 1024, 1, 18))
    check('body_len 9 MiB → 服务端断开连接', oversizeClosed === true)

    const badVerClosed = await serverCloses(frameHeader(0, 2, 18))
    check('ver=2 → 服务端断开连接', badVerClosed === true)

    const pong = await pingGetsPong()
    check('合法 PING 收到 PONG（对照：端口没坏，拒绝是针对性的）', pong === true)

    /* ===== 服务端日志兜底：失败路径也不该把正文写进日志 ===== */
    await sleep(500)
    const serverLog = readFileSync(server.logFile, 'utf8')
    const leak = serverLog.includes('m5-tamper.bin') || serverLog.includes('超'.repeat(10))
    check('服务端日志无文件名与正文', !leak, `日志 ${serverLog.length} 字节；泄漏=${leak}`)
  } finally {
    for (const client of [A, B]) {
      if (client) await closeClient(client)
    }
    try {
      server?.proc.kill()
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
