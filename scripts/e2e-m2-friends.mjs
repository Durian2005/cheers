/**
 * M2 好友域界面级实测（T2.7 验收，可重复执行）。
 *
 * 起三个真实客户端进程（A/B/C），各自独立的 WebView2 数据目录与调试端口，
 * 走完整链路并断言界面上真的出现/消失了什么：
 *
 *   链一 主链：A 搜 B → 申请 → B 红点 → B 同意 → 双方列表出现 → 在线点亮起
 *   链二 拒绝：C 申请 A → A 拒绝 → C 侧静默（无红点/无条目/无提示）
 *   链三 登出：A 登出回登录页 → 重新登录 → 列表重新拉取且不含 C
 *   链四 离线：杀掉 B 进程 → A 侧 B 行 ≤10s 置灰、在线点熄灭
 *
 * 用法（Windows，Node ≥ 22 自带 WebSocket，无需装依赖）：
 *   1. mongod 在跑；2. dotnet run --project server 在跑；
 *   3. cd client && npx tauri build --debug --no-bundle
 *   4. node scripts/e2e-m2-friends.mjs
 *
 * 截图落在 `.screenshots/`（已 gitignore）。退出码 0 = 全部断言通过。
 */
import { spawn } from 'node:child_process'
import { existsSync, mkdirSync, writeFileSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'

const ROOT = path.resolve(import.meta.dirname, '..')
const EXE = process.env.PEERLINE_EXE ?? path.join(ROOT, 'target', 'debug', 'peerline-client.exe')
const SHOT_DIR = path.join(ROOT, '.screenshots')
const SERVER_ADDR = process.env.PEERLINE_ADDR ?? '127.0.0.1:9000'

// 账号编号由服务端分配（protocol §3.3）：注册后才拿得到，所以这里不能预置常量名。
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
 * 所以必须走原型上的原生 setter 再派发事件。
 */
const HELPERS = `
window.__e2e = {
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
  rows() {
    return [...document.querySelectorAll('.contacts .row')].map((r) => ({
      name: r.querySelector('.name')?.textContent.trim() ?? '',
      offline: r.classList.contains('offline'),
      presenceOn: !!r.querySelector('.presence.on'),
    }))
  },
  requests() {
    return [...document.querySelectorAll('.contacts .request')].map((r) => ({
      name: r.querySelector('.name')?.textContent.trim() ?? '',
      msg: r.querySelector('.msg')?.textContent.trim() ?? '',
    }))
  },
  results() {
    return [...document.querySelectorAll('.dialog .result')].map((r) => ({
      name: r.querySelector('.name')?.textContent.trim() ?? '',
      btn: r.querySelector('.btn')?.textContent.trim() ?? '',
    }))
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
function launch(tag, port) {
  const dataDir = path.join(os.tmpdir(), `peerline-wv-${tag}-${STAMP}`)
  mkdirSync(dataDir, { recursive: true })
  const proc = spawn(EXE, [], {
    env: {
      ...process.env,
      // 两个实例共用同一个 WebView2 用户数据目录会抢浏览器进程，必须分开
      WEBVIEW2_USER_DATA_FOLDER: dataDir,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --no-sandbox`,
    },
    stdio: 'ignore',
  })
  return { proc, dataDir }
}

async function newClient(tag, port) {
  const { proc, dataDir } = launch(tag, port)
  const cdp = new Cdp(port, tag)
  await cdp.connect()
  await cdp.waitFor(
    `document.readyState === 'complete' && !!document.querySelector('.card')`,
    30000,
  )
  await cdp.eval(HELPERS)
  return { cdp, proc, dataDir }
}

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

/** 打开加好友弹层并搜索，返回结果行。 */
async function searchUser(cdp, username) {
  await cdp.eval(`document.querySelector('.contacts .compose').click(); true`)
  await cdp.waitFor(`!!document.querySelector('.dialog')`, 5000)
  await cdp.eval(`(() => {
    window.__e2e.fill(document.querySelector('.dialog .search input'), ${JSON.stringify(username)})
    return true
  })()`)
  await cdp.waitFor(`window.__e2e.results().length > 0`, 8000)
  return cdp.eval(`window.__e2e.results()`)
}

/** 点「添加」→ 展开验证消息 → 发送。 */
async function sendRequest(cdp, note) {
  await cdp.eval(`window.__e2e.clickBtn('添加')`)
  await cdp.waitFor(`!!document.querySelector('.compose-note input')`, 5000)
  if (note) {
    await cdp.eval(`(() => {
      window.__e2e.fill(document.querySelector('.compose-note input'), ${JSON.stringify(note)})
      return true
    })()`)
  }
  await cdp.eval(`window.__e2e.clickBtn('发送')`)
}

async function main() {
  if (!existsSync(EXE)) {
    console.error(`找不到客户端可执行文件：${EXE}`)
    console.error('先构建：cd client && npx tauri build --debug --no-bundle')
    process.exit(2)
  }
  mkdirSync(SHOT_DIR, { recursive: true })

  const A = await newClient('a', 9333)
  const B = await newClient('b', 9334)
  const C = await newClient('c', 9335)
  const clients = [A, B, C]

  try {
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

    /* ===== 链一：A 加 B ===== */
    await A.cdp.eval(`window.__e2e.nav('联系人').click(); true`)
    await sleep(400)
    // 好友列表是登录后异步拉的：固定 sleep 猜不准，等空态真的出现
    const empty = await A.cdp.waitFor(`window.__e2e.text('.contacts .empty .title')`, 10000)
    check('A 初始联系人列表为空态', empty === '还没有好友', String(empty))

    const found = await searchUser(A.cdp, USER_B)
    check('A 搜索 B 出现结果且按钮为「添加」', found[0]?.btn === '添加', JSON.stringify(found))

    await sendRequest(A.cdp, '我是甲，加个好友')
    const waited = await A.cdp.waitFor(`window.__e2e.results()[0]?.btn === '等待验证'`, 8000)
    check('A 发申请后按钮变「等待验证」', !!waited, JSON.stringify(await A.cdp.eval(`window.__e2e.results()`)))
    await A.cdp.shot('m2-01-add-friend-dialog')

    const dot = await B.cdp.waitFor(`window.__e2e.text('nav.rail .dot')`, 8000)
    check('B 导航栏红点出现且计数为 1', dot === '1', String(dot))

    await B.cdp.eval(`window.__e2e.nav('联系人').click(); true`)
    await sleep(400)
    const badge = await B.cdp.eval(`window.__e2e.text('.contacts .badge')`)
    check('B 联系人入口徽标为 1', badge === '1', String(badge))

    await B.cdp.eval(`document.querySelector('.contacts .entry').click(); true`)
    await sleep(400)
    const reqs = await B.cdp.eval(`window.__e2e.requests()`)
    check(
      'B「新的朋友」显示 A 的申请与验证消息',
      reqs.length === 1 && reqs[0].name === '甲' && reqs[0].msg.includes('加个好友'),
      JSON.stringify(reqs),
    )
    await B.cdp.shot('m2-02-new-friends-request')

    await B.cdp.eval(`window.__e2e.clickBtn('同意')`)
    // 待处理面板的空态是自己写的 `.empty-title`，不走 EmptyState 组件（与联系人面板不同）
    const cleared = await B.cdp.waitFor(
      `window.__e2e.requests().length === 0 && !!document.querySelector('.contacts .empty-title')`,
      8000,
    )
    check('B 同意后待处理清空', !!cleared, JSON.stringify(await B.cdp.eval(`window.__e2e.requests()`)))

    await B.cdp.eval(`document.querySelector('.contacts .back').click(); true`)
    const bRows = await B.cdp.waitFor(`window.__e2e.rows().length ? window.__e2e.rows() : null`, 8000)
    check(
      'B 好友列表出现 A 且在线点亮起',
      !!bRows && bRows.some((r) => r.name === '甲' && r.presenceOn && !r.offline),
      JSON.stringify(bRows),
    )

    const aRows = await A.cdp.waitFor(`window.__e2e.rows().length ? window.__e2e.rows() : null`, 8000)
    check(
      'A 侧无需刷新即出现 B（friend:added 推送生效）',
      !!aRows && aRows.some((r) => r.name === '乙' && r.presenceOn && !r.offline),
      JSON.stringify(aRows),
    )
    await A.cdp.eval(`document.querySelector('.dialog .close')?.click(); true`)
    await sleep(300)
    await A.cdp.shot('m2-03-contacts-online')

    /* ===== 链二：C 申请 A，A 拒绝 ===== */
    await C.cdp.eval(`window.__e2e.nav('联系人').click(); true`)
    await sleep(300)
    await searchUser(C.cdp, USER_A)
    await sendRequest(C.cdp, '')
    await C.cdp.waitFor(`window.__e2e.results()[0]?.btn === '等待验证'`, 8000)

    const aDot = await A.cdp.waitFor(`window.__e2e.text('nav.rail .dot')`, 8000)
    check('A 收到 C 的申请后红点为 1', aDot === '1', String(aDot))

    await A.cdp.eval(`document.querySelector('.contacts .entry').click(); true`)
    await sleep(400)
    const aReqs = await A.cdp.eval(`window.__e2e.requests()`)
    check('A 待处理里是 C', aReqs.length === 1 && aReqs[0].name === '丙', JSON.stringify(aReqs))

    await A.cdp.eval(`window.__e2e.clickBtn('拒绝')`)
    const aCleared = await A.cdp.waitFor(`window.__e2e.requests().length === 0`, 8000)
    check('A 拒绝后待处理清空', !!aCleared, JSON.stringify(await A.cdp.eval(`window.__e2e.requests()`)))

    await sleep(1500)
    const cDot = await C.cdp.eval(`window.__e2e.text('nav.rail .dot')`)
    const cRows = await C.cdp.eval(`window.__e2e.rows()`)
    const cNotice = await C.cdp.eval(`window.__e2e.text('.banner, .error, .form-error')`)
    check(
      '拒绝对 C 静默：无红点、无条目、无提示',
      !cDot && cRows.length === 0 && !cNotice,
      `dot=${cDot} rows=${JSON.stringify(cRows)} notice=${cNotice}`,
    )
    await C.cdp.eval(`document.querySelector('.dialog .close')?.click(); true`)
    await C.cdp.shot('m2-04-reject-silent')

    /* ===== 链三：A 登出 → 重新登录 ===== */
    await A.cdp.eval(`document.querySelector('nav.rail .logout').click(); true`)
    const backToAuth = await A.cdp.waitFor(
      `!document.querySelector('nav.rail') && !!document.querySelector('.card')`,
      10000,
    )
    check('A 登出回到登录页', !!backToAuth)

    await submitForm(A.cdp, '登录', USER_A, PASS, '')
    await A.cdp.waitFor(`!!document.querySelector('nav.rail')`, 15000)
    await A.cdp.eval(`window.__e2e.nav('联系人').click(); true`)
    const reRows = await A.cdp.waitFor(`window.__e2e.rows().length ? window.__e2e.rows() : null`, 8000)
    check(
      '重新登录后列表只有 B（无 C 残留）',
      !!reRows && reRows.length === 1 && reRows[0].name === '乙',
      JSON.stringify(reRows),
    )

    /* ===== 链四：杀掉 B，A 侧置灰 ===== */
    B.proc.kill()
    const t0 = Date.now()
    const greyed = await A.cdp.waitFor(
      `window.__e2e.rows().some(r => r.name === '乙' && r.offline)`,
      12000,
      300,
    )
    const cost = Date.now() - t0
    check('B 下线后 A 侧 B 行 ≤10s 置灰', !!greyed && cost <= 10000, `${cost}ms`)

    const finalRows = await A.cdp.eval(`window.__e2e.rows()`)
    check(
      '置灰行同时在线点熄灭',
      finalRows.some((r) => r.name === '乙' && r.offline && !r.presenceOn),
      JSON.stringify(finalRows),
    )
    await A.cdp.shot('m2-05-contacts-offline')
  } finally {
    for (const cli of clients) {
      try {
        cli.proc.kill()
      } catch {
        // 进程可能已被链四杀掉，忽略
      }
    }
  }

  const failed = results.filter((r) => !r.ok)
  console.log(`\n===== 汇总：${results.length - failed.length}/${results.length} 通过 =====`)
  if (failed.length) {
    console.log('失败项：')
    for (const f of failed) console.log(` - ${f.name}`)
    process.exitCode = 1
  }
}

main().catch((e) => {
  console.error('致命错误：', e.message)
  process.exitCode = 2
})
