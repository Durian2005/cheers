/**
 * 界面重载不掉登录 的回归验收。
 *
 * 背景：桌面壳里 WebView2 的原生右键菜单带着「刷新」，F5 也能重载页面。
 * 重载只清掉前端的 Pinia，会话 / 凭据 / P2P 都还在 Rust 侧跑着——但界面若
 * 按初始值渲染就是登录页，用户看到的是「我明明登着，怎么被踢出来了」。
 *
 * 这个脚本就是来钉住那一环的，断言全部落在真实界面上：
 *
 *   链一 登录 → 状态栏「已连接」+ 昵称
 *   链二 CDP `Page.reload()` → 必须还停在主界面，状态栏与昵称不变
 *   链三 右键菜单被拦住（背景区），输入框里仍放行（要能右键粘贴）
 *   链四 主动登出后再 reload → 必须留在登录页（恢复不能把人"诈"回主界面）
 *
 * 用法（Windows，Node ≥ 22 自带 WebSocket）：
 *   1. mongod 在跑；2. 服务端在跑（9000）；
 *   3. cd client && npx tauri build --debug --no-bundle
 *   4. node scripts/e2e-reload-session.mjs
 *
 * 账号默认取库里的演示账号，可用环境变量覆盖：
 *   PEERLINE_ACCOUNT=202609001 PEERLINE_PASSWORD='Demo#2026' node scripts/e2e-reload-session.mjs
 *
 * 退出码 0 = 全部断言通过。
 */
import { spawn } from 'node:child_process'
import { existsSync, mkdirSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'

const ROOT = path.resolve(import.meta.dirname, '..')
const EXE = process.env.PEERLINE_EXE ?? path.join(ROOT, 'target', 'debug', 'peerline-client.exe')
const SERVER_ADDR = process.env.PEERLINE_ADDR ?? '127.0.0.1:9000'
const ACCOUNT = process.env.PEERLINE_ACCOUNT ?? '202609001'
const PASSWORD = process.env.PEERLINE_PASSWORD ?? 'Demo#2026'

const STAMP = new Date().toISOString().replace(/[-:T]/g, '').slice(0, 14)
const PORT = 9501

const results = []
function check(name, ok, detail = '') {
  results.push({ name, ok })
  console.log(`${ok ? '[PASS]' : '[FAIL]'} ${name}${detail ? `  -> ${detail}` : ''}`)
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

/* ---------- CDP 客户端（与 e2e-m2 同源，只留本脚本用得到的部分） ---------- */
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
      }, 20000)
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
}

/** 注入页面的取值/操作工具（v-model 只认原生 setter + input 事件）。 */
const HELPERS = `
window.__e2e = {
  fill(el, v) {
    const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, v)
    el.dispatchEvent(new Event('input', { bubbles: true }))
    el.dispatchEvent(new Event('change', { bubbles: true }))
  },
  byLabel(text) {
    const field = [...document.querySelectorAll('.form .field')].find(
      (f) => f.querySelector('.label')?.textContent.trim() === text
    )
    return field ? field.querySelector('input') : null
  },
  text(sel) { const e = document.querySelector(sel); return e ? e.textContent.trim() : null },
}
true
`

function launch(tag, port) {
  const dataDir = path.join(os.tmpdir(), `peerline-wv-${tag}-${STAMP}`)
  mkdirSync(dataDir, { recursive: true })
  const proc = spawn(EXE, [], {
    env: {
      ...process.env,
      // 独立档案 + 独立 WebView2 数据目录：不碰用户本机正在用的那份
      WEBVIEW2_USER_DATA_FOLDER: dataDir,
      PEERLINE_PROFILE: tag,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --no-sandbox`,
    },
    stdio: 'ignore',
  })
  return { proc, dataDir }
}

/** 等页面可交互，并把取值工具注入进去（重载后要重注，页面上下文是新的）。 */
async function ready(cdp, ms = 30000) {
  const ok = await cdp.waitFor(
    `document.readyState === 'complete' && (!!document.querySelector('nav.rail') || !!document.querySelector('.card'))`,
    ms,
  )
  if (!ok) throw new Error(`[${cdp.tag}] 页面没起来`)
  await cdp.eval(HELPERS)
}

async function login(cdp) {
  await cdp.eval(`(() => {
    const H = window.__e2e
    H.fill(H.byLabel('服务端地址'), ${JSON.stringify(SERVER_ADDR)})
    H.fill(H.byLabel('账号编号'), ${JSON.stringify(ACCOUNT)})
    H.fill(H.byLabel('密码'), ${JSON.stringify(PASSWORD)})
    return true
  })()`)
  await sleep(150)
  await cdp.eval(`(() => {
    const btn = document.querySelector('form.form button.submit')
    if (!btn) return false
    btn.click()
    return true
  })()`)
}

async function main() {
  if (!existsSync(EXE)) {
    console.error(`找不到客户端可执行文件：${EXE}`)
    console.error('先构建：cd client && npx tauri build --debug --no-bundle')
    process.exit(2)
  }

  const { proc } = launch('reload', PORT)
  const cdp = new Cdp(PORT, 'reload')

  try {
    await cdp.connect()
    await ready(cdp)

    /* ===== 链一：登录成功，记下界面上的身份与状态 ===== */
    await login(cdp)
    const landed = await cdp.waitFor(`!!document.querySelector('nav.rail')`, 20000)
    if (!landed) {
      const why = await cdp.eval(`window.__e2e.text('.form-error, .field-error, .banner')`)
      throw new Error(
        `登录没进主界面（${why ?? '无提示'}）。默认账号是演示号 ${ACCOUNT}，` +
          `若库里没有它，用 PEERLINE_ACCOUNT / PEERLINE_PASSWORD 换成自己的`,
      )
    }
    check('登录进主界面', true)

    // 等状态栏落到「已连接」：恢复重放的是 `conn:state`，它得是登录后的真值
    const connected = await cdp.waitFor(
      `document.querySelector('.statusbar .status')?.getAttribute('class')?.includes('connected')`,
      15000,
    )
    check('状态栏显示已连接', !!connected)

    const nicknameBefore = await cdp.eval(`window.__e2e.text('.statusbar .user')`)
    check('状态栏显示当前昵称', !!nicknameBefore, nicknameBefore ?? '')
    // 打个标记：重载后它应该消失，否则说明页面根本没重载（断言会因为假象而通过）
    await cdp.eval(`window.__reloadMarker = 'before'; true`)

    /* ===== 链二：右键菜单里那个「刷新」等价于 Page.reload ===== */
    await cdp.send('Page.reload', { ignoreCache: false })
    // 重载后的上下文是新的：先确认旧标记真的没了，再重新注入工具
    const markGone = await cdp.waitFor(`typeof window.__reloadMarker === 'undefined'`, 20000)
    check('页面确实重载了（旧上下文标记已消失）', !!markGone)

    await ready(cdp)
    const stillIn = await cdp.waitFor(`!!document.querySelector('nav.rail')`, 20000)
    check('重载后仍停在主界面（没被踢回登录页）', !!stillIn)

    const connectedAfter = await cdp.waitFor(
      `document.querySelector('.statusbar .status')?.getAttribute('class')?.includes('connected')`,
      15000,
    )
    check('重载后状态栏仍是已连接', !!connectedAfter)

    const nicknameAfter = await cdp.eval(`window.__e2e.text('.statusbar .user')`)
    check('重载后昵称与登录时一致', nicknameAfter === nicknameBefore, `${nicknameBefore} -> ${nicknameAfter}`)

    /* ===== 链三：右键菜单的取舍 ===== */
    const menuOnBody = await cdp.eval(`(() => {
      const ev = new MouseEvent('contextmenu', { bubbles: true, cancelable: true })
      document.body.dispatchEvent(ev)
      return ev.defaultPrevented
    })()`)
    check('背景右键被拦住（浏览器菜单不再弹出）', menuOnBody === true)

    const menuInInput = await cdp.eval(`(() => {
      const el = document.querySelector('input, textarea')
      if (!el) return 'no-input'
      const ev = new MouseEvent('contextmenu', { bubbles: true, cancelable: true })
      el.dispatchEvent(ev)
      return ev.defaultPrevented
    })()`)
    check('输入框右键放行（保留粘贴）', menuInInput === false || menuInInput === 'no-input')

    /* ===== 链四：登出后重载必须回到登录页 ===== */
    await cdp.eval(`(() => { const b = document.querySelector('nav.rail button.logout'); if (b) b.click(); return !!b })()`)
    const backToGuest = await cdp.waitFor(`!!document.querySelector('.card')`, 15000)
    check('点登出回登录页', !!backToGuest)

    await cdp.send('Page.reload', {})
    await sleep(1500)
    await ready(cdp)
    const guestAfterLogout = await cdp.waitFor(`!!document.querySelector('.card') && !document.querySelector('nav.rail')`, 15000)
    check('登出后重载仍停在登录页（恢复不会诈尸）', !!guestAfterLogout)
  } finally {
    proc.kill()
  }

  const failed = results.filter((r) => !r.ok)
  console.log(`\n${results.length - failed.length}/${results.length} 通过`)
  if (failed.length) {
    console.log('失败项：', failed.map((r) => r.name).join(' / '))
    process.exit(1)
  }
}

main().catch((err) => {
  console.error(err)
  process.exit(1)
})
