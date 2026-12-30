/**
 * M3 消息域界面级实测（T3.9 验收，可重复执行）。
 *
 * 起三个真实客户端进程（A/B/C），各自独立的 WebView2 数据目录、本地库与调试端口，
 * 断言的是**界面上真的出现了什么**，而不是内部状态好不好看：
 *
 *   链一 主链：A 从联系人点 B → 发文本 → 双向上屏 → 状态从 sending 变 delivered；
 *         B 打开会话后回 READ，A 侧升级为已读
 *   链二 不串台：A 同时与 B、C 对话，两条会话的内容互不污染
 *   链三 离线补发：杀掉 B → A 发 → 「等待对方上线」→ B 重启登录 → 自动补发并变 delivered
 *   链四 重启历史：A 重启登录 → 历史与顺序仍在
 *   链五 输入法：组词状态下按 Enter 不发送（中文体验的硬要求）
 *
 * 用法（Windows，Node ≥ 22 自带 WebSocket，无需装依赖）：
 *   1. mongod 在跑；2. dotnet run --project server 在跑；
 *   3. cd client && npx tauri build --debug --no-bundle
 *   4. node scripts/e2e-m3-chat.mjs
 *
 * 截图落在 `.screenshots/`（已 gitignore）。退出码 0 = 全部断言通过。
 */
import { spawn } from 'node:child_process'
import { existsSync, mkdirSync, openSync, writeFileSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'

const ROOT = path.resolve(import.meta.dirname, '..')
const EXE = process.env.PEERLINE_EXE ?? path.join(ROOT, 'target', 'debug', 'peerline-client.exe')
const SHOT_DIR = path.join(ROOT, '.screenshots')
const SERVER_ADDR = process.env.PEERLINE_ADDR ?? '127.0.0.1:9000'

// 账号编号由服务端分配（protocol §3.3）：注册时拿不到，所以只留空变量，注册后再赋值。
// STAMP 仍要给每个实例的 WebView2 数据目录去重。
const STAMP = new Date().toISOString().replace(/[-:T]/g, '').slice(0, 14)
const PASS = 'Passw0rd!2026'
let USER_A = ''
let USER_B = ''
let USER_C = ''

const results = []
function check(name, ok, detail = '') {
  results.push({ name, ok })
  console.log(`${ok ? '[PASS]' : '[FAIL]'} ${name}${detail ? `  -> ${detail}` : ''}`)
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

/* ---------- CDP 客户端 ---------- */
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
        // 进程刚起，调试端口还没监听：继续等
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
      }, 20000)
      this.pending.set(id, { res, rej, timer })
      this.ws.send(JSON.stringify({ id, method, params }))
    })
  }

  /** 在页面里求值并按值序列化返回。页面抛异常时带原文抛出，不用猜。 */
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

  /** 轮询直到表达式为真；超时返回最后一次取值（断言里用它输出实际观测值）。 */
  async waitFor(expression, ms = 8000, step = 250) {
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
    const file = path.join(SHOT_DIR, `${name}.png`)
    writeFileSync(file, Buffer.from(r.data, 'base64'))
    return file
  }
}

/**
 * 注入页面的取值/操作工具。
 *
 * 关键点：v-model 只认 `input` 事件，`el.value = x` 改的是 DOM 属性，
 * 组件状态不会更新，提交时静默 return——看起来就像按钮坏了。
 * 所以必须走原型上的原生 setter 再派发事件（input 与 textarea 的 setter 不同）。
 */
const HELPERS = `
window.__e2e = {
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
  /** 导航栏某一栏的角标文本；没有角标返回 null。 */
  navDot(label) {
    const b = this.nav(label)
    return b?.querySelector('.dot')?.textContent.trim() ?? null
  },
  text(sel) { const e = document.querySelector(sel); return e ? e.textContent.trim() : null },
  rows() {
    return [...document.querySelectorAll('.contacts .row')].map((r) => ({
      name: r.querySelector('.name')?.textContent.trim() ?? '',
      offline: r.classList.contains('offline'),
      presenceOn: !!r.querySelector('.presence.on'),
    }))
  },
  results() {
    return [...document.querySelectorAll('.dialog .result')].map((r) => ({
      name: r.querySelector('.name')?.textContent.trim() ?? '',
      btn: r.querySelector('.btn')?.textContent.trim() ?? '',
    }))
  },
  /** 点联系人里某位好友（用昵称前缀匹配：.name 里可能还带个性签名）。 */
  openWith(name) {
    const row = [...document.querySelectorAll('.contacts .row')].find((r) =>
      (r.querySelector('.name')?.textContent ?? '').includes(name)
    )
    if (!row) return false
    row.click()
    return true
  },
  /** 会话列表里的行（按对方 userId 或昵称）。 */
  sessions() {
    return [...document.querySelectorAll('.sessions .row')].map((r) => ({
      peer: r.dataset.peer ?? '',
      name: r.querySelector('.name')?.textContent.trim() ?? '',
      preview: r.querySelector('.preview')?.textContent.trim() ?? '',
      badge: r.querySelector('.badge')?.textContent.trim() ?? null,
    }))
  },
  openSession(peer) {
    const row = document.querySelector('.sessions .row[data-peer="' + peer + '"]')
    if (!row) return false
    row.click()
    return true
  },
  /** 当前会话的气泡：内容 + 状态文案 + 是否失败。 */
  bubbles() {
    return [...document.querySelectorAll('.thread .line')].map((l) => ({
      out: l.classList.contains('out'),
      content: l.querySelector('.bubble')?.textContent.trim() ?? '',
      failed: !!l.querySelector('.bubble.failed'),
      state: l.querySelector('.state-text')?.textContent.trim() ?? '',
      delivered: !!l.querySelector('.state svg path'),
    }))
  },
  bubbleTexts() {
    return [...document.querySelectorAll('.thread .bubble')].map((b) => b.textContent.trim())
  },
  clickBtn(text) {
    const b = [...document.querySelectorAll('button')].find(
      (x) => x.textContent.trim() === text && !x.disabled
    )
    if (b) b.click()
    return !!b
  },
}
true
`

/* ---------- 启动客户端 ---------- */

/**
 * 起一个实例。
 *
 * `profile` 决定三件事，缺一不可：
 * - `WEBVIEW2_USER_DATA_FOLDER`：否则多个实例抢同一个浏览器进程；
 * - `PEERLINE_PROFILE`：否则共用同一个本地库与**同一张自签证书**，后者会让
 *   服务端的指纹→账号索引互相覆盖，表现为「好友在线却连不上」；
 * - 调试端口：CDP 要靠它接进页面。
 */
function launch(tag, port, dataDir) {
  const dir = dataDir ?? path.join(os.tmpdir(), `peerline-wv-${tag}-${STAMP}`)
  mkdirSync(dir, { recursive: true })

  // stderr 落文件：客户端把「拒绝 ACK」「落库失败」「P2P 被拒」都写在这里，
  // 界面断言失败时，第一现场就是它。丢掉 stderr 等于把最有力的证据扔了。
  const logFile = path.join(SHOT_DIR, `client-${tag}-${STAMP}.log`)
  const log = openSync(logFile, 'a')

  const proc = spawn(EXE, [], {
    env: {
      ...process.env,
      WEBVIEW2_USER_DATA_FOLDER: dir,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --no-sandbox`,
      PEERLINE_PROFILE: tag,
    },
    stdio: ['ignore', log, log],
  })

  return { proc, dataDir: dir, logFile }
}

async function newClient(tag, port, dataDir) {
  const { proc, dataDir: dir } = launch(tag, port, dataDir)
  const cdp = new Cdp(port, tag)
  await cdp.connect()
  await cdp.waitFor(
    `document.readyState === 'complete' && !!document.querySelector('.card')`,
    30000,
  )
  await cdp.eval(HELPERS)
  return { cdp, proc, dataDir: dir, tag, port }
}

/** 关掉实例。等进程真的退出，避免重启时抢同一个数据目录。 */
async function closeClient(client) {
  try {
    client.proc.kill()
  } catch {
    // 已经退出
  }
  for (let i = 0; i < 40; i += 1) {
    if (client.proc.exitCode !== null) break
    await sleep(150)
  }
  await sleep(800)
}

/* ---------- 页面动作 ---------- */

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
      const H = window.__e2e
      H.fill(H.byLabel('服务端地址'), ${JSON.stringify(SERVER_ADDR)})
      H.fill(H.byLabel('密码'), ${JSON.stringify(password)})
      H.fill(H.byLabel('确认密码'), ${JSON.stringify(password)})
      H.fill(H.byLabel('昵称'), ${JSON.stringify(nickname)})
      return true
    })()`)
    await sleep(150)
    await cdp.eval(`document.querySelector('form.form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); true`)
    const assigned = await cdp.waitFor(`window.__e2e.text('.banner code.account')`, 15000)
    if (!assigned) {
      const why = await cdp.eval(`window.__e2e.text('.banner, .form-error, .field-error')`)
      throw new Error(`[${cdp.tag}] 注册后没拿到账号编号：${why}`)
    }
    return assigned
  }

  await cdp.eval(`(() => {
    const H = window.__e2e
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
 * 打开加好友弹层并搜索，等到**目标那一条**出现后返回全部结果。
 *
 * 关键在最后一个 `waitFor` 的判据：搜索结果存在 store 里，弹层重开时
 * 关键词是空的、结果却还是上一次的。只等「结果非空」会立刻被上一次的结果满足，
 * 于是拿到的是别人的行，「点添加」自然落空。
 * 所以按昵称等目标出现，而不是等「有结果」。
 */
async function searchUser(cdp, username, expectName) {
  await cdp.eval(`document.querySelector('.contacts .compose').click(); true`)
  await cdp.waitFor(`!!document.querySelector('.dialog')`, 5000)

  await cdp.eval(`(() => {
    window.__e2e.fill(document.querySelector('.dialog .search input'), ${JSON.stringify(username)})
    return true
  })()`)

  await cdp.waitFor(
    `window.__e2e.results().some(r => r.name === ${JSON.stringify(expectName)})`,
    10000,
  )
  return cdp.eval(`window.__e2e.results()`)
}

/** 点「添加」→ 展开验证消息 → 发送。 */
async function sendRequest(cdp, note) {
  const opened = await cdp.eval(`window.__e2e.clickBtn('添加')`)
  if (!opened) {
    throw new Error(`[${cdp.tag}] 找不到可点的「添加」按钮：${JSON.stringify(await cdp.eval(`window.__e2e.results()`))}`)
  }

  await cdp.waitFor(`!!document.querySelector('.compose-note input')`, 5000)
  if (note) {
    await cdp.eval(`(() => {
      window.__e2e.fill(document.querySelector('.compose-note input'), ${JSON.stringify(note)})
      return true
    })()`)
  }
  await cdp.eval(`window.__e2e.clickBtn('发送')`)
}

/** 在接收方的「新的朋友」里同意第一条申请。 */
async function acceptFirstRequest(cdp) {
  await cdp.eval(`window.__e2e.nav('联系人').click(); true`)
  await sleep(400)
  await cdp.eval(`document.querySelector('.contacts .entry').click(); true`)
  const appeared = await cdp.waitFor(
    `document.querySelectorAll('.contacts .request').length > 0`,
    8000,
  )
  if (!appeared) return false
  await cdp.eval(`window.__e2e.clickBtn('同意')`)
  await cdp.waitFor(`document.querySelectorAll('.contacts .request').length === 0`, 8000)
  await cdp.eval(`document.querySelector('.contacts .back').click(); true`)
  return true
}

/** 从联系人点某位好友，切到消息栏并打开会话。 */
async function openChatWith(cdp, name) {
  await cdp.eval(`window.__e2e.nav('联系人').click(); true`)
  await cdp.waitFor(`window.__e2e.rows().length > 0`, 8000)

  const clicked = await cdp.eval(`window.__e2e.openWith(${JSON.stringify(name)})`)
  if (!clicked) return false

  // 点完应切到消息栏：会话列表 + 聊天头出现
  return cdp.waitFor(
    `!!document.querySelector('.sessions') && window.__e2e.text('.head-name') === ${JSON.stringify(name)}`,
    8000,
  )
}

/** 往输入框填字并点发送。 */
async function sendMessage(cdp, text) {
  await cdp.eval(`(() => {
    const ta = document.querySelector('.composer .input')
    if (!ta) return false
    window.__e2e.fillArea(ta, ${JSON.stringify(text)})
    return true
  })()`)
  await sleep(120)

  const clicked = await cdp.eval(`(() => {
    const b = document.querySelector('.composer .send')
    if (!b || b.disabled) return false
    b.click()
    return true
  })()`)

  if (!clicked) throw new Error(`[${cdp.tag}] 发送按钮不可用（内容为空或超长）`)
  return clicked
}

/* ---------- 主流程 ---------- */
async function main() {
  if (!existsSync(EXE)) {
    console.error(`找不到客户端可执行文件：${EXE}`)
    console.error('先构建：cd client && npx tauri build --debug --no-bundle')
    process.exit(2)
  }
  mkdirSync(SHOT_DIR, { recursive: true })
  console.log(`账号：A=${USER_A} B=${USER_B} C=${USER_C}`)

  let A = await newClient('a', 9333)
  let B = await newClient('b', 9334)
  const C = await newClient('c', 9335)

  const all = [A, B, C]

  try {
    /* ===== 准备：注册并登录三个账号（编号由服务端分配） ===== */
    const registered = []
    for (const [cli, nick] of [
      [A, '甲'],
      [B, '乙'],
      [C, '丙'],
    ]) {
      const account = await submitForm(cli.cdp, '注册', '', PASS, nick)
      check(`注册 ${nick} 拿到编号`, /^\d{9,}$/.test(account), account)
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
    for (const peer of [B, C]) {
      const name = peer === B ? '乙' : '丙'

      await A.cdp.eval(`window.__e2e.nav('联系人').click(); true`)
      await sleep(300)
      const found = await searchUser(A.cdp, peer === B ? USER_B : USER_C, name)
      const target = found.find((r) => r.name === name)
      check(`A 搜到 ${name}`, !!target && target.btn === '添加', JSON.stringify(found))

      await sendRequest(A.cdp, `我是甲，加个好友`)
      await A.cdp.waitFor(
        `window.__e2e.results().some(r => r.name === ${JSON.stringify(name)} && r.btn === '等待验证')`,
        8000,
      )
      await A.cdp.eval(`document.querySelector('.dialog .close')?.click(); true`)
      await sleep(200)

      const accepted = await acceptFirstRequest(peer.cdp)
      check(`${name} 同意好友申请`, accepted)
    }

    await A.cdp.waitFor(`window.__e2e.rows().length >= 2`, 8000)
    const aRows = await A.cdp.eval(`window.__e2e.rows()`)
    check('A 好友列表有乙和丙', aRows.filter((r) => ['乙', '丙'].includes(r.name)).length === 2, JSON.stringify(aRows))

    /* ===== 链一：A → B 主链 ===== */
    const opened = await openChatWith(A.cdp, '乙')
    check('A 从联系人点乙后切到消息栏并打开会话', !!opened, String(await A.cdp.eval(`window.__e2e.text('.head-name')`)))

    await sendMessage(A.cdp, '在吗？我是甲')
    const firstBubble = await A.cdp.waitFor(
      `window.__e2e.bubbles().length > 0 ? window.__e2e.bubbles() : null`,
      8000,
    )
    check(
      'A 侧气泡立刻上屏且方向为「自己发的」',
      !!firstBubble && firstBubble[0].content === '在吗？我是甲' && firstBubble[0].out,
      JSON.stringify(firstBubble),
    )

    // 状态收敛：既没有「发送中/未送达」文案，也没有失败样式，且出现对勾
    const delivered = await A.cdp.waitFor(
      `(() => { const b = window.__e2e.bubbles()[0]; return b && !b.failed && b.state === '' && b.delivered ? b : null })()`,
      15000,
    )
    check('A 侧状态收敛为已送达（无失败样式 + 对勾）', !!delivered, JSON.stringify(await A.cdp.eval(`window.__e2e.bubbles()`)))
    await A.cdp.shot('m3-01-chat-sent')

    // B 此刻停在消息栏、没打开该会话：应出现未读角标
    // 角标在导航栏上，停在哪一栏都看得见；但会话列表要切到消息栏才渲染。
    // B 刚才是从联系人面板返回的，这里必须显式切回，不能靠上一步的残留状态。
    const bDot = await B.cdp.waitFor(`window.__e2e.navDot('消息')`, 10000)
    check('B 收到消息后消息栏角标为 1', bDot === '1', String(bDot))

    await B.cdp.eval(`window.__e2e.nav('消息').click(); true`)
    await B.cdp.waitFor(`!!document.querySelector('.sessions')`, 5000)

    const bSessions = await B.cdp.eval(`window.__e2e.sessions()`)
    check(
      'B 会话列表出现与甲的会话且预览为原文',
      bSessions.some((s) => s.name === '甲' && s.preview === '在吗？我是甲'),
      JSON.stringify(bSessions),
    )
    await B.cdp.shot('m3-02-unread-badge')

    const bPeer = bSessions.find((s) => s.name === '甲')?.peer
    await B.cdp.eval(`window.__e2e.openSession(${JSON.stringify(bPeer)})`)
    const bOpened = await B.cdp.waitFor(
      `window.__e2e.text('.head-name') === '甲' && window.__e2e.bubbleTexts().length > 0`,
      8000,
    )
    check('B 点开会话看到原文', !!bOpened, JSON.stringify(await B.cdp.eval(`window.__e2e.bubbleTexts()`)))

    // 已读回执（protocol §4.5）：B 打开会话后回 READ，A 侧第一条从已送达升级为已读。
    const aRead = await A.cdp.waitFor(
      `(() => { const b = window.__e2e.bubbles()[0]; return b && b.state === '已读' && b.delivered ? b : null })()`,
      10000,
    )
    check(
      'B 打开会话后 A 侧气泡变为已读',
      !!aRead,
      JSON.stringify(await A.cdp.eval(`window.__e2e.bubbles()`)),
    )

    const dotCleared = await B.cdp.waitFor(`window.__e2e.navDot('消息') === null`, 8000)
    check('B 打开会话后角标清零', !!dotCleared, String(await B.cdp.eval(`window.__e2e.navDot('消息')`)))

    // 双向：B 回一句，A 侧应收到
    await sendMessage(B.cdp, '在，我是乙')
    const aGot = await A.cdp.waitFor(
      `window.__e2e.bubbleTexts().includes('在，我是乙') ? window.__e2e.bubbleTexts() : null`,
      10000,
    )
    check('A 收到乙的回复（双向上屏）', !!aGot, JSON.stringify(aGot))

    const aInbound = await A.cdp.eval(`window.__e2e.bubbles().filter(b => !b.out).length`)
    check('A 侧收到的消息渲染为「对方发的」（左对齐）', aInbound >= 1, String(aInbound))
    await A.cdp.shot('m3-03-bidirectional')

    /* ===== 链二：A ↔ C 不串台 ===== */
    const cOpened = await openChatWith(A.cdp, '丙')
    check('A 切到与丙的会话', !!cOpened, String(await A.cdp.eval(`window.__e2e.text('.head-name')`)))

    const beforeC = await A.cdp.eval(`window.__e2e.bubbleTexts()`)
    check('与丙的会话是空的（不串入与乙的历史）', beforeC.length === 0, JSON.stringify(beforeC))

    await sendMessage(A.cdp, '丙你好，这是另一条线')
    await A.cdp.waitFor(`window.__e2e.bubbleTexts().includes('丙你好，这是另一条线')`, 8000)

    const cDot = await C.cdp.waitFor(`window.__e2e.navDot('消息')`, 10000)
    check('丙收到消息后角标为 1', cDot === '1', String(cDot))

    await C.cdp.eval(`window.__e2e.nav('消息').click(); true`)
    await C.cdp.waitFor(`!!document.querySelector('.sessions')`, 5000)

    const cSessions = await C.cdp.eval(`window.__e2e.sessions()`)
    const cPeer = cSessions.find((s) => s.name === '甲')?.peer
    await C.cdp.eval(`window.__e2e.openSession(${JSON.stringify(cPeer)})`)
    const cSees = await C.cdp.waitFor(
      `window.__e2e.bubbleTexts().includes('丙你好，这是另一条线') ? window.__e2e.bubbleTexts() : null`,
      8000,
    )
    check('丙只收到发给自己的那条', !!cSees && !cSees.includes('在吗？我是甲'), JSON.stringify(cSees))

    // 切回乙的会话：不应出现发给丙的内容
    await A.cdp.eval(`window.__e2e.nav('消息').click(); true`)
    const aBPeer = (await A.cdp.eval(`window.__e2e.sessions()`)).find((s) => s.name === '乙')?.peer
    await A.cdp.eval(`window.__e2e.openSession(${JSON.stringify(aBPeer)})`)
    await sleep(400)
    const backB = await A.cdp.eval(`window.__e2e.bubbleTexts()`)
    check(
      '切回与乙的会话不含发给丙的内容',
      backB.includes('在吗？我是甲') && !backB.includes('丙你好，这是另一条线'),
      JSON.stringify(backB),
    )
    await A.cdp.shot('m3-04-no-crosstalk')

    /* ===== 链三：B 离线 → A 发 → 显示排队 → B 上线自动补发 ===== */
    const bDataDir = B.dataDir
    await closeClient(B)

    await A.cdp.eval(`window.__e2e.nav('消息').click(); true`)
    await A.cdp.eval(`window.__e2e.openSession(${JSON.stringify(aBPeer)})`)
    await sleep(400)

    // 用产品自己的观测点判离线：聊天头部的在线状态来自 friend:presence，
    // 比 `child.exitCode` 可靠（后者在 Windows 上要等 'exit' 事件，而且
    // WebView2 子进程退不退是另一回事，跟"服务端还认为你在不在线"无关）。
    const bOffline = await A.cdp.waitFor(
      `(window.__e2e.text('.head-state') ?? '').includes('离线')`,
      12000,
    )
    check('B 关闭后 A 侧头部显示离线', !!bOffline, String(await A.cdp.eval(`window.__e2e.text('.head-state')`)))

    await sendMessage(A.cdp, '你离线时发的')

    const queued = await A.cdp.waitFor(
      `(() => { const b = window.__e2e.bubbles().find(x => x.content === '你离线时发的'); return b && b.state === '等待对方上线' ? b : null })()`,
      15000,
    )
    check('离线发送时气泡标注「等待对方上线」', !!queued, JSON.stringify(await A.cdp.eval(`window.__e2e.bubbles()`)))
    await A.cdp.shot('m3-05-queued-offline')

    // B 重启（同一个数据目录 + 同一个 profile = 同一份历史与同一张证书）
    B = await newClient('b', 9344, bDataDir)
    await submitForm(B.cdp, '登录', USER_B, PASS, '')
    const bBack = await B.cdp.waitFor(`!!document.querySelector('nav.rail')`, 20000)
    check('B 重启后登录成功', !!bBack)

    // 补发触发链：B 上线 → 服务端 presence → A 收到 → 建连 → attach → 补发
    // B 登录后会接回上次会话并立刻回 READ：这条可能直接从「等待对方上线」变成「已读」，
    // 所以两种收敛都算通过（`delivered` 对勾仍在）。
    const replayed = await A.cdp.waitFor(
      `(() => { const b = window.__e2e.bubbles().find(x => x.content === '你离线时发的'); return b && (b.state === '' || b.state === '已读') && !b.failed && b.delivered ? b : null })()`,
      30000,
    )
    check('B 上线后离线消息自动补发并变已送达', !!replayed, JSON.stringify(await A.cdp.eval(`window.__e2e.bubbles()`)))

    // B 是重启后的新进程：这条守的是「补发消息走的是 msg:new 事件，
    // 而不是只在打开会话时从库里读出来」——后者会让用户永远看不到新消息。
    //
    // 两种结局都算送到：出现角标，或者消息已经躺在展开着的会话里。
    // 后者是因为客户端登录后会接回「上次打开的会话」，此时未读本来就是 0——
    // 消息就在眼前，再给一个角标反而是噪音。
    const bLive = await B.cdp.waitFor(
      `(() => { const dot = window.__e2e.navDot('消息');
         if (dot) return 'dot:' + dot;
         return window.__e2e.bubbleTexts().includes('你离线时发的') ? 'visible' : null })()`,
      15000,
    )
    const bDiag = await B.cdp.eval(`window.__e2e.sessions()`)
    check('B 侧实时看到补发的消息（角标，或已在眼前）', !!bLive, `方式=${bLive} sessions=${JSON.stringify(bDiag)}`)

    const bSessions2 = await B.cdp.eval(`window.__e2e.sessions()`)
    const bPeer2 = bSessions2.find((s) => s.name === '甲')?.peer
    await B.cdp.eval(`window.__e2e.openSession(${JSON.stringify(bPeer2)})`)
    const bSees = await B.cdp.waitFor(
      `window.__e2e.bubbleTexts().includes('你离线时发的') ? window.__e2e.bubbleTexts() : null`,
      10000,
    )
    check('B 打开会话看到补发的那条', !!bSees, JSON.stringify(bSees))

    // 补发的那条是「打开会话之前就收到」的。若把它当成"历史已加载"，
    // 打开时会跳过拉历史，聊天区就只剩这一条——这条断言守的是那个回归。
    // 历史是异步拉的，所以单独等它出现，而不是复用上一条的取值时刻。
    const bHistory = await B.cdp.waitFor(
      `window.__e2e.bubbleTexts().includes('在吗？我是甲') ? window.__e2e.bubbleTexts() : null`,
      10000,
    )
    check('B 打开会话时连带加载了历史（不止补发那一条）', !!bHistory, JSON.stringify(bHistory))
    await B.cdp.shot('m3-06-replayed')

    /* ===== 链四：A 重启后历史仍在 ===== */
    const aDataDir = A.dataDir
    const expected = await A.cdp.eval(`window.__e2e.bubbleTexts()`)
    await closeClient(A)
    A = await newClient('a', 9343, aDataDir)
    await submitForm(A.cdp, '登录', USER_A, PASS, '')
    await A.cdp.waitFor(`!!document.querySelector('nav.rail')`, 20000)

    await A.cdp.eval(`window.__e2e.nav('消息').click(); true`)
    const aSessions = await A.cdp.waitFor(
      `window.__e2e.sessions().length > 0 ? window.__e2e.sessions() : null`,
      10000,
    )
    check('A 重启后会话列表仍在', !!aSessions && aSessions.length >= 2, JSON.stringify(aSessions))

    const aBPeer2 = aSessions?.find((s) => s.name === '乙')?.peer
    await A.cdp.eval(`window.__e2e.openSession(${JSON.stringify(aBPeer2)})`)
    const history = await A.cdp.waitFor(
      `window.__e2e.bubbleTexts().length > 0 ? window.__e2e.bubbleTexts() : null`,
      10000,
    )
    check(
      'A 重启后历史与顺序仍在',
      JSON.stringify(history) === JSON.stringify(expected),
      `重启前 ${JSON.stringify(expected)} / 重启后 ${JSON.stringify(history)}`,
    )
    await A.cdp.shot('m3-07-history-after-restart')

    /* ===== 链五：输入法组词时 Enter 不发送 ===== */
    const before = await A.cdp.eval(`window.__e2e.bubbleTexts().length`)
    await A.cdp.eval(`(() => {
      const ta = document.querySelector('.composer .input')
      window.__e2e.fillArea(ta, '这是组词中的草稿')
      ta.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }))
      ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, isComposing: true }))
      return true
    })()`)
    await sleep(600)

    const after = await A.cdp.eval(`window.__e2e.bubbleTexts().length`)
    const draftKept = await A.cdp.eval(`document.querySelector('.composer .input').value`)

    check('组词时按 Enter 不发送（气泡数不变）', after === before, `${before} → ${after}`)
    check('组词时按 Enter 草稿保留在输入框', draftKept === '这是组词中的草稿', String(draftKept))

    // 组词结束（compositionend）后同样的 Enter 应当发送
    await A.cdp.eval(`(() => {
      const ta = document.querySelector('.composer .input')
      ta.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true }))
      ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
      return true
    })()`)
    const sentAfter = await A.cdp.waitFor(
      `window.__e2e.bubbleTexts().includes('这是组词中的草稿') ? window.__e2e.bubbleTexts() : null`,
      10000,
    )
    check('组词结束后 Enter 正常发送', !!sentAfter, JSON.stringify(sentAfter))
    await A.cdp.shot('m3-08-ime-enter')

    /* ===== 第四链复跑：数据一致性的最后一眼 ===== */
    const summary = await A.cdp.eval(`window.__e2e.sessions()`)
    console.log(`\n最终会话列表（A）：${JSON.stringify(summary, null, 0)}`)
  } finally {
    for (const cli of [A, B, C]) {
      try {
        cli.proc.kill()
      } catch {
        // 已退出
      }
    }
  }

  const failed = results.filter((r) => !r.ok)
  console.log(`\n===== ${results.length - failed.length}/${results.length} 通过 =====`)
  if (failed.length > 0) {
    console.log('失败项：')
    for (const item of failed) console.log(`  - ${item.name}`)
    process.exit(1)
  }
}

main().catch((err) => {
  console.error('\n实测中断：', err)
  process.exit(1)
})
