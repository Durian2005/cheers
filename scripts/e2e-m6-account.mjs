/**
 * M6 账号与记录管理验收：删除聊天记录（单条 / 整个会话 / 全部）+ 修改密码。
 *
 * 起两个真实客户端（A/B），走完整链路并断言界面上真的少了什么：
 *
 *   链一 A、B 注册 → 互加好友 → A 发两条消息
 *   链二 A 右键最后一条 → 确认条 → 删除 → 只剩一条，且会话列表预览跟着变成第一条
 *   链三 A 右键会话 → 删除 → 会话从列表消失
 *   链四 A 重新发一条 → 设置页「清空全部聊天记录」→ 列表清空
 *   链五 B 改密码 → 回登录页 → 旧密码被拒 → 新密码登录成功
 *
 * 为什么值得单开一个脚本：删除与改密都是**破坏性**操作，必须验证"界面上真的没了"，
 * 而不是只看接口返回 ok。尤其是改密，服务端撤销 token 之后客户端若没回登录页，
 * 用户下一条消息就会撞上 1003，看起来像"改完就坏了"。
 *
 * 用法（Windows，Node ≥ 22 自带 WebSocket）：
 *   1. mongod 在跑；2. 服务端在跑（9000）；
 *   3. cd client && npx tauri build --debug --no-bundle
 *   4. node scripts/e2e-m6-account.mjs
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

// 账号编号由服务端分配（protocol §3.3），注册后才拿得到。
const STAMP = new Date().toISOString().replace(/[-:T]/g, '').slice(0, 14)
const PASS = 'Passw0rd!2026'
const NEW_PASS = 'Passw0rd!2027'
let USER_A = ''
let USER_B = ''

const results = []
function check(name, ok, detail = '') {
  results.push({ name, ok })
  console.log(`${ok ? '[PASS]' : '[FAIL]'} ${name}${detail ? `  -> ${detail}` : ''}`)
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

/* ---------- CDP 客户端（与 e2e-m2 同源） ---------- */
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
  nav(label) {
    return [...document.querySelectorAll('nav.rail button.item')].find(
      (b) => b.querySelector('.label')?.textContent.trim() === label
    )
  },
  text(sel) { const e = document.querySelector(sel); return e ? e.textContent.trim() : null },
  clickBtn(text) {
    const b = [...document.querySelectorAll('button')].find(
      (x) => x.textContent.trim() === text && !x.disabled
    )
    if (b) b.click()
    return !!b
  },
  requests() {
    return [...document.querySelectorAll('.contacts .request')].map((r) => ({
      name: r.querySelector('.name')?.textContent.trim() ?? '',
    }))
  },
  results() {
    return [...document.querySelectorAll('.dialog .result')].map((r) => ({
      name: r.querySelector('.name')?.textContent.trim() ?? '',
      btn: r.querySelector('.btn')?.textContent.trim() ?? '',
    }))
  },
  /** 消息气泡数量（.thread 里每条消息一个 .line）。 */
  bubbles() { return document.querySelectorAll('.thread .line').length },
  /**
   * 登录状态机快照：判断"这一轮登录结果落定了没有"只看 store，不看 DOM。
   * DOM 的 .form-error 会滞后一帧，拿它当等待条件可能读到上一轮的残留。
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
}
true
`

function launch(tag, port) {
  const dataDir = path.join(os.tmpdir(), `peerline-wv-${tag}-${STAMP}`)
  mkdirSync(dataDir, { recursive: true })
  const proc = spawn(EXE, [], {
    env: {
      ...process.env,
      // 每个实例独立的 WebView2 数据目录与档案，否则会抢浏览器进程 / 串本地库
      WEBVIEW2_USER_DATA_FOLDER: dataDir,
      PEERLINE_PROFILE: tag,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --no-sandbox`,
    },
    stdio: 'ignore',
  })
  return { proc, dataDir }
}

async function newClient(tag, port) {
  const { proc } = launch(tag, port)
  const cdp = new Cdp(port, tag)
  await cdp.connect()
  await cdp.waitFor(`document.readyState === 'complete' && !!document.querySelector('.card')`, 30000)
  await cdp.eval(HELPERS)
  return { cdp, proc }
}

/** 切 tab、填字段、提交；注册时返回分配到的编号。 */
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
    await submitAuthForm(cdp)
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
  await submitAuthForm(cdp)
  return account
}

/** 提交登录/注册表单：点按钮而不是派发 submit 事件。 */
async function submitAuthForm(cdp) {
  // 直接 `dispatchEvent(new Event('submit'))` 在"改密后重新挂载的登录页"上不生效
  // （事件监听绑在旧节点上），换成点真实按钮，和用户操作一致。
  const clicked = await cdp.eval(`(() => {
    const btn = document.querySelector('form.form button.submit')
    if (!btn) return false
    btn.click()
    return true
  })()`)
  if (!clicked) {
    await cdp.eval(
      `document.querySelector('form.form').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })); true`,
    )
  }
}

/** 在聊天输入框里打字并回车发送。 */
async function sendText(cdp, text) {
  await cdp.eval(`(() => {
    const el = document.querySelector('.composer .input')
    const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, ${JSON.stringify(text)})
    el.dispatchEvent(new Event('input', { bubbles: true }))
    el.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
    return true
  })()`)
  await sleep(700)
}

/** 右键第 n 个（从 0 起）匹配元素。 */
function contextMenu(selector, index) {
  return `(() => {
    const nodes = [...document.querySelectorAll(${JSON.stringify(selector)})]
    const el = nodes[${index}]
    if (!el) return false
    el.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))
    return true
  })()`
}

async function main() {
  if (!existsSync(EXE)) {
    console.error(`找不到客户端可执行文件：${EXE}`)
    console.error('先构建：cd client && npx tauri build --debug --no-bundle')
    process.exit(2)
  }

  console.log('启动两个客户端…')
  const A = await newClient('m6a', 9401)
  const B = await newClient('m6b', 9402)
  const cleanup = () => {
    A.proc.kill()
    B.proc.kill()
  }

  try {
    /* ===== 准备：注册并登录 ===== */
    USER_A = await submitForm(A.cdp, '注册', '', PASS, '甲')
    USER_B = await submitForm(B.cdp, '注册', '', PASS, '乙')
    check(`注册 A 拿到编号`, /^\d{9,}$/.test(USER_A), USER_A)
    check(`注册 B 拿到编号`, /^\d{9,}$/.test(USER_B), USER_B)

    await submitForm(A.cdp, '登录', USER_A, PASS, '')
    check('A 登录进主界面', !!(await A.cdp.waitFor(`!!document.querySelector('nav.rail')`, 20000)))
    await submitForm(B.cdp, '登录', USER_B, PASS, '')
    check('B 登录进主界面', !!(await B.cdp.waitFor(`!!document.querySelector('nav.rail')`, 20000)))

    /* ===== 加好友 ===== */
    await A.cdp.eval(`window.__e2e.nav('联系人').click(); true`)
    await A.cdp.waitFor(`!!document.querySelector('.contacts .compose')`, 8000)
    await A.cdp.eval(`document.querySelector('.contacts .compose').click(); true`)
    await A.cdp.waitFor(`!!document.querySelector('.dialog .search input')`, 6000)
    await A.cdp.eval(`(() => {
      window.__e2e.fill(document.querySelector('.dialog .search input'), ${JSON.stringify(USER_B)})
      return true
    })()`)
    await A.cdp.waitFor(`window.__e2e.results().length > 0`, 10000)
    console.log('  搜索结果:', JSON.stringify(await A.cdp.eval(`window.__e2e.results()`)))
    // 用弹层内的精确选择器：整页里还有聊天区的「发送」按钮，按文字找会点错。
    console.log('  点添加成功:', await A.cdp.eval(
      `(() => { const b = document.querySelector('.dialog .result .btn'); if (b) { b.click(); return true } return false })()`,
    ))
    console.log('  验证框展开:', await A.cdp.eval(`!!document.querySelector('.compose-note input')`))
    // 「添加」会展开验证消息输入框；不等它出现就点「发送」，点的是个还不存在的按钮。
    await A.cdp.waitFor(`!!document.querySelector('.compose-note input')`, 8000)
    console.log('  点发送成功:', await A.cdp.eval(
      `(() => { const b = document.querySelector('.dialog .btn.primary'); if (b) { b.click(); return true } return false })()`,
    ))
    // 申请成功后弹层不会自动关，只把按钮改成「等待验证」——这里手动收起，免得挡住后面点击
    const sent = await A.cdp.waitFor(`(document.querySelector('.dialog')?.innerText ?? '').includes('等待验证')`, 8000)
    check('A 发出好友申请（按钮变等待验证）', !!sent)
    await A.cdp.eval(`document.querySelector('.dialog .close')?.click(); true`)
    await A.cdp.waitFor(`!document.querySelector('.dialog')`, 5000)
    await sleep(800)

    await B.cdp.eval(`window.__e2e.nav('联系人').click(); true`)
    await B.cdp.waitFor(`!!document.querySelector('.contacts .entry')`, 10000)
    // 「新的朋友」是独立面板：不切过去，申请列表根本不会渲染
    await B.cdp.eval(`document.querySelector('.contacts .entry').click(); true`)
    await sleep(400)
    const pending = await B.cdp.waitFor(`window.__e2e.requests().length > 0`, 15000)
    check('B 收到好友申请', !!pending)
    await B.cdp.eval(`window.__e2e.clickBtn('同意')`)
    await sleep(1200)

    await A.cdp.eval(`window.__e2e.nav('联系人').click(); true`)
    const hasFriend = await A.cdp.waitFor(`document.querySelectorAll('.contacts .row').length > 0`, 15000)
    check('A 联系人里出现 B', !!hasFriend)

    /* ===== 发两条消息 ===== */
    await A.cdp.eval(`document.querySelector('.contacts .row').click(); true`)
    await A.cdp.waitFor(`!!document.querySelector('.composer .input')`, 10000)
    await sendText(A.cdp, '第一条消息')
    await sendText(A.cdp, '第二条消息')
    const twoBubbles = await A.cdp.waitFor(`window.__e2e.bubbles() >= 2`, 15000)
    check('A 侧有两条消息', !!twoBubbles, `实际 ${await A.cdp.eval(`window.__e2e.bubbles()`)}`)

    /* ===== 链二：删除单条 ===== */
    await A.cdp.eval(contextMenu('.thread .line', 1))
    const bar = await A.cdp.waitFor(`!!document.querySelector('.confirm .confirm-title')`, 6000)
    check('右键消息弹出确认条', !!bar, String(await A.cdp.eval(`window.__e2e.text('.confirm .confirm-title')`)))

    await A.cdp.eval(
      `[...document.querySelectorAll('.confirm button')].find(b => b.textContent.trim() === '删除').click(); true`,
    )
    const oneLeft = await A.cdp.waitFor(`window.__e2e.bubbles() === 1`, 8000)
    check('删单条后界面只剩一条', !!oneLeft, `实际 ${await A.cdp.eval(`window.__e2e.bubbles()`)}`)

    const preview = await A.cdp.waitFor(`window.__e2e.text('.sessions .row .preview')`, 8000)
    check('会话列表预览跟着变成第一条', preview === '第一条消息', String(preview))

    /* ===== 链三：删除整个会话 ===== */
    await A.cdp.eval(contextMenu('.sessions .row', 0))
    check('右键会话弹出确认条', !!(await A.cdp.waitFor(`!!document.querySelector('.confirm')`, 6000)))
    await A.cdp.eval(
      `[...document.querySelectorAll('.confirm button')].find(b => b.textContent.trim() === '删除').click(); true`,
    )
    const empty = await A.cdp.waitFor(`document.querySelectorAll('.sessions .row').length === 0`, 10000)
    check('会话从列表消失', !!empty)

    /* ===== 链四：清空全部 ===== */
    await A.cdp.eval(`window.__e2e.nav('联系人').click(); true`)
    await A.cdp.waitFor(`document.querySelectorAll('.contacts .row').length > 0`, 10000)
    await A.cdp.eval(`document.querySelector('.contacts .row').click(); true`)
    await A.cdp.waitFor(`!!document.querySelector('.composer .input')`, 10000)
    await sendText(A.cdp, '清空前的一条')
    check('删除会话后还能重新发消息', !!(await A.cdp.waitFor(`window.__e2e.bubbles() >= 1`, 15000)))

    await A.cdp.eval(`window.__e2e.nav('设置').click(); true`)
    await A.cdp.waitFor(`!!document.querySelector('.settings')`, 10000)
    await A.cdp.eval(
      `[...document.querySelectorAll('.side-item')].find(b => b.textContent.trim() === '消息').click(); true`,
    )
    await sleep(400)
    console.log(
      '  设置页按钮:',
      JSON.stringify(
        await A.cdp.eval(`[...document.querySelectorAll('.settings .panel button')].map(b => b.textContent.trim()).filter(Boolean)`),
      ),
    )
    await A.cdp.waitFor(
      `!![...document.querySelectorAll('button')].find(b => b.textContent.trim() === '清空全部聊天记录')`,
      6000,
    )
    await A.cdp.eval(`window.__e2e.clickBtn('清空全部聊天记录')`)
    await sleep(200)
    check(
      '第一次点是"待确认"，不会立刻清空',
      (await A.cdp.eval(`window.__e2e.text('.settings .actions .btn')`)) === '确认清空全部',
    )
    await A.cdp.eval(`window.__e2e.clickBtn('确认清空全部')`)
    check('清空后提示已清空', !!(await A.cdp.waitFor(`window.__e2e.text('.settings .flash')`, 8000)))

    await A.cdp.eval(`window.__e2e.nav('消息').click(); true`)
    check('清空后会话列表为空', !!(await A.cdp.waitFor(`document.querySelectorAll('.sessions .row').length === 0`, 10000)))

    /* ===== 链五：改密码 ===== */
    await B.cdp.eval(`window.__e2e.nav('设置').click(); true`)
    await B.cdp.waitFor(`!!document.querySelector('.settings')`, 10000)
    await B.cdp.eval(
      `[...document.querySelectorAll('.side-item')].find(b => b.textContent.trim() === '账号安全').click(); true`,
    )
    check('账号安全分组有改密表单', !!(await B.cdp.waitFor(`!!document.querySelector('#pw-old')`, 6000)))

    await B.cdp.eval(`(() => {
      const set = (sel, v) => {
        const el = document.querySelector(sel)
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(el, v)
        el.dispatchEvent(new Event('input', { bubbles: true }))
      }
      set('#pw-old', ${JSON.stringify(PASS)})
      set('#pw-new', ${JSON.stringify(NEW_PASS)})
      set('#pw-confirm', ${JSON.stringify(NEW_PASS)})
      return true
    })()`)
    await sleep(300)
    await B.cdp.eval(`window.__e2e.clickBtn('修改密码')`)

    check('改完密码回到登录页', !!(await B.cdp.waitFor(`!!document.querySelector('.card')`, 20000)))

    await submitForm(B.cdp, '登录', USER_B, PASS, '')
    // 等这一轮在 store 里落定（命令已返回 + 事件已到达）再读文案：
    // 只等 DOM 会读到上一轮残留，紧接着的下一次提交就落在命令在途窗口里被忽略。
    const oldSettled = await B.cdp.waitFor(
      `(() => { const s = window.__e2e.authState(); return !!s && s.submitting === false && s.pending === false && !!s.error })()`,
      12000,
    )
    const oldRejected = oldSettled ? await B.cdp.waitFor(`window.__e2e.text('.form-error')`, 3000) : null
    check('旧密码登录被拒', !!oldRejected, String(oldRejected))

    await sleep(1200)
    await submitForm(B.cdp, '登录', USER_B, NEW_PASS, '')
    let relogged = await B.cdp.waitFor(`!!document.querySelector('nav.rail')`, 15000)
    if (!relogged) {
      // 兜底：整页重载再走一次。改密后 AuthView 是重新挂载的，
      // 旧节点上的监听可能还没换过来——重载能排除这一层，
      // 重载后仍失败就说明是真问题，不是脚本时序。
      console.log('  首次提交无反应，重载页面后重试')
      await B.cdp.eval(`location.reload(); true`)
      await B.cdp.waitFor(`document.readyState === 'complete' && !!document.querySelector('.card')`, 25000)
      await B.cdp.eval(HELPERS)
      await submitForm(B.cdp, '登录', USER_B, NEW_PASS, '')
      relogged = await B.cdp.waitFor(`!!document.querySelector('nav.rail')`, 20000)
    }
    if (!relogged) {
      console.log('  卡片文本:', JSON.stringify(await B.cdp.eval(`document.querySelector('.card')?.innerText?.slice(0,200)`)))
      console.log('  按钮文案:', JSON.stringify(await B.cdp.eval(`[...document.querySelectorAll('form.form button')].map(b => b.textContent.trim())`)))
      console.log('  仍停在登录页:', await B.cdp.eval(`!!document.querySelector('.card')`))
      console.log(
        '  字段值:',
        JSON.stringify(await B.cdp.eval(`[...document.querySelectorAll('form.form input')].map(i => i.value)`)),
      )
      console.log(
        '  错误元素:',
        JSON.stringify(
          await B.cdp.eval(
            `[...document.querySelectorAll('.field-error, .form-error, .banner')].map(e => e.textContent.trim())`,
          ),
        ),
      )
    }
    check('新密码登录成功', !!relogged)
  } finally {
    cleanup()
  }

  const failed = results.filter((r) => !r.ok)
  console.log(`\n汇总：${results.length - failed.length}/${results.length} 通过`)
  if (failed.length > 0) {
    console.log('失败项：')
    for (const item of failed) console.log(`  - ${item.name}`)
  }
  process.exit(failed.length === 0 ? 0 : 1)
}

main().catch((err) => {
  console.error('实测中断：', err)
  process.exit(1)
})
