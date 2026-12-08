/**
 * M7 自定义头像验收：选照片 → 居中裁切压缩 → 保存 → 好友侧可见 → 切回内置。
 *
 * 起两个真实客户端（A/B），断言的是**界面上真的换了图**，不是接口返回 ok：
 *
 *   链一 A、B 注册登录 → A 加 B、B 同意
 *   链二 A 进设置 → 初始是内置款（无 img）→ 选照片 → 预览变成 JPEG data URI
 *   链三 A 保存 → B 的联系人列表里 A 的头像变成照片（服务端 66 推送生效）
 *   链四 A 点内置色块 → 保存 → B 侧照片消失（能切回去，不是单向门）
 *
 * 为什么必须跑真界面：头像是「压缩 + 裁切 + data URI + 下发」四段拼起来的，
 * 单测只能覆盖服务端校验与 Rust 本地校验，**压缩那一段在 canvas 里**，
 * 只有真 WebView 才能证明「选一张 200×200 的图，最后存进去的是十几 KB 的 JPEG」。
 *
 * 文件怎么送进 input：原生文件对话框无法用 CDP 驱动，改用 `DOM.setFileInputFiles`
 * 直接给 input 元素塞路径——它会正常触发 change 事件，走的是和用户选图一样的代码路径。
 *
 * 用法（Windows，Node ≥ 22 自带 WebSocket）：
 *   1. mongod 在跑；2. 服务端在跑（9000）；
 *   3. cd client && npx tauri build --debug --no-bundle
 *   4. node scripts/e2e-m7-avatar.mjs
 *
 * 退出码 0 = 全部断言通过。
 */
import { spawn } from 'node:child_process'
import { existsSync, mkdirSync, statSync, writeFileSync } from 'node:fs'
import { deflateSync } from 'node:zlib'
import os from 'node:os'
import path from 'node:path'

const ROOT = path.resolve(import.meta.dirname, '..')
const EXE = process.env.PEERLINE_EXE ?? path.join(ROOT, 'target', 'debug', 'peerline-client.exe')
const SERVER_ADDR = process.env.PEERLINE_ADDR ?? '127.0.0.1:9000'

const STAMP = new Date().toISOString().replace(/[-:T]/g, '').slice(0, 14)
const PASS = 'Passw0rd!2026'
let USER_A = ''
let USER_B = ''

const results = []
function check(name, ok, detail = '') {
  results.push({ name, ok })
  console.log(`${ok ? '[PASS]' : '[FAIL]'} ${name}${detail ? `  -> ${detail}` : ''}`)
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

/* ---------- 造一张测试图片 ---------- */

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

/**
 * 写一张横向渐变的 PNG。
 *
 * 刻意不用纯色：纯色压出来只有几百字节，`drawImage` 有没有真的重采样都看不出来；
 * 渐变有横向细节，压缩后几 KB，能同时验证「解码 → 裁切 → 重采样 → 编码」整条路。
 */
function writeGradientPng(file, size) {
  const stride = size * 3 + 1
  const raw = Buffer.alloc(stride * size)
  for (let y = 0; y < size; y += 1) {
    const row = y * stride
    raw[row] = 0 // filter: none
    for (let x = 0; x < size; x += 1) {
      const p = row + 1 + x * 3
      raw[p] = Math.round((x / (size - 1)) * 255)
      raw[p + 1] = Math.round((y / (size - 1)) * 255)
      raw[p + 2] = 160
    }
  }

  const chunk = (type, data) => {
    const len = Buffer.alloc(4)
    len.writeUInt32BE(data.length, 0)
    const body = Buffer.concat([Buffer.from(type, 'ascii'), data])
    const crc = Buffer.alloc(4)
    crc.writeUInt32BE(crc32(body), 0)
    return Buffer.concat([len, body, crc])
  }

  const ihdr = Buffer.alloc(13)
  ihdr.writeUInt32BE(size, 0)
  ihdr.writeUInt32BE(size, 4)
  ihdr[8] = 8 // bit depth
  ihdr[9] = 2 // color type: truecolor

  writeFileSync(
    file,
    Buffer.concat([
      Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
      chunk('IHDR', ihdr),
      chunk('IDAT', deflateSync(raw)),
      chunk('IEND', Buffer.alloc(0)),
    ]),
  )
}

/* ---------- CDP 客户端（与 e2e-m2/m6 同源） ---------- */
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

async function submitAuthForm(cdp) {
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

/**
 * 把本地文件塞进 `<input type="file">`。
 *
 * 原生文件对话框无法用 CDP 驱动（它不在 WebView 的渲染树里），
 * 而 `DOM.setFileInputFiles` 是浏览器内部的接口：给 input 元素设好文件后
 * 会正常派发 input/change 事件，走的与用户选图完全相同的代码路径。
 */
async function setFileInput(cdp, selector, filePath) {
  await cdp.send('DOM.enable')
  const r = await cdp.send('Runtime.evaluate', {
    expression: `document.querySelector(${JSON.stringify(selector)})`,
  })
  if (!r.result?.objectId) {
    throw new Error(`[${cdp.tag}] 页面上找不到 ${selector}`)
  }
  await cdp.send('DOM.setFileInputFiles', { objectId: r.result.objectId, files: [filePath] })
}

async function main() {
  if (!existsSync(EXE)) {
    console.error(`找不到客户端可执行文件：${EXE}`)
    console.error('先构建：cd client && npx tauri build --debug --no-bundle')
    process.exit(2)
  }

  const imgPath = path.join(os.tmpdir(), `peerline-avatar-${STAMP}.png`)
  writeGradientPng(imgPath, 200)
  console.log(`测试图片：${imgPath}（200×200，${statSync(imgPath).size} B）`)

  console.log('启动两个客户端…')
  const A = await newClient('m7a', 9501)
  const B = await newClient('m7b', 9502)
  const cleanup = () => {
    A.proc.kill()
    B.proc.kill()
  }

  try {
    /* ===== 链一：注册登录 + 加好友 ===== */
    USER_A = await submitForm(A.cdp, '注册', '', PASS, '头像甲')
    USER_B = await submitForm(B.cdp, '注册', '', PASS, '头像乙')
    check('注册 A 拿到编号', /^U-\d{4}-\d{4,}$/.test(USER_A), USER_A)
    check('注册 B 拿到编号', /^U-\d{4}-\d{4,}$/.test(USER_B), USER_B)

    await submitForm(A.cdp, '登录', USER_A, PASS, '')
    check('A 登录进主界面', !!(await A.cdp.waitFor(`!!document.querySelector('nav.rail')`, 20000)))
    await submitForm(B.cdp, '登录', USER_B, PASS, '')
    check('B 登录进主界面', !!(await B.cdp.waitFor(`!!document.querySelector('nav.rail')`, 20000)))

    await A.cdp.eval(`window.__e2e.nav('联系人').click(); true`)
    await A.cdp.waitFor(`!!document.querySelector('.contacts .compose')`, 8000)
    await A.cdp.eval(`document.querySelector('.contacts .compose').click(); true`)
    await A.cdp.waitFor(`!!document.querySelector('.dialog .search input')`, 6000)
    await A.cdp.eval(`(() => {
      window.__e2e.fill(document.querySelector('.dialog .search input'), ${JSON.stringify(USER_B)})
      return true
    })()`)
    await A.cdp.waitFor(`window.__e2e.results().length > 0`, 10000)
    await A.cdp.eval(
      `(() => { const b = document.querySelector('.dialog .result .btn'); if (b) { b.click(); return true } return false })()`,
    )
    // 「添加」会展开验证消息输入框；不等它出现就点「发送」，点的是个还不存在的按钮。
    await A.cdp.waitFor(`!!document.querySelector('.compose-note input')`, 8000)
    await A.cdp.eval(
      `(() => { const b = document.querySelector('.dialog .btn.primary'); if (b) { b.click(); return true } return false })()`,
    )
    const sent = await A.cdp.waitFor(
      `(document.querySelector('.dialog')?.innerText ?? '').includes('等待验证')`,
      8000,
    )
    check('A 发出好友申请', !!sent)
    await A.cdp.eval(`document.querySelector('.dialog .close')?.click(); true`)
    await A.cdp.waitFor(`!document.querySelector('.dialog')`, 5000)
    await sleep(800)

    await B.cdp.eval(`window.__e2e.nav('联系人').click(); true`)
    await B.cdp.waitFor(`!!document.querySelector('.contacts .entry')`, 10000)
    // 「新的朋友」是独立面板：不切过去，申请列表根本不会渲染
    await B.cdp.eval(`document.querySelector('.contacts .entry').click(); true`)
    await sleep(400)
    check('B 收到好友申请', !!(await B.cdp.waitFor(`window.__e2e.requests().length > 0`, 15000)))
    await B.cdp.eval(`window.__e2e.clickBtn('同意')`)
    await sleep(1500)

    /* ===== 链二：A 选照片，预览变 JPEG ===== */
    await A.cdp.eval(`window.__e2e.nav('设置').click(); true`)
    check('设置页打开且停在个人资料', !!(await A.cdp.waitFor(`!!document.querySelector('.avatar-grid')`, 10000)))

    const beforeImgs = await A.cdp.eval(`document.querySelectorAll('.avatar-current img').length`)
    check('初始头像是内置款（没有 img）', beforeImgs === 0, `img 数 ${beforeImgs}`)

    await setFileInput(A.cdp, '.file-input', imgPath)
    const dataUriLen = await A.cdp.waitFor(
      `(() => {
         const img = document.querySelector('.avatar-current img')
         return img && img.src.startsWith('data:image/jpeg;base64,') ? img.src.length : 0
       })()`,
      15000,
    )
    check('选图后预览变成 JPEG data URI', dataUriLen > 0, `${dataUriLen} 字符`)
    check(
      '压缩结果在 48 KB 上限内',
      dataUriLen > 0 && dataUriLen <= 48 * 1024,
      `${(dataUriLen / 1024).toFixed(1)} KB`,
    )

    /* ===== 链三：保存 → 好友侧可见 ===== */
    await A.cdp.eval(`window.__e2e.clickBtn('保存资料')`)
    const saved = await A.cdp.waitFor(`window.__e2e.text('.flash') === '已保存'`, 15000)
    check('A 保存资料成功', !!saved, String(await A.cdp.eval(`window.__e2e.text('.flash, .hint.bad')`)))

    await B.cdp.eval(`window.__e2e.nav('联系人').click(); true`)
    await B.cdp.waitFor(`!!document.querySelector('.contacts')`, 8000)
    // B 之前为了同意申请切到了「新的朋友」面板，好友列表根本没渲染——
    // 不点返回，`.contacts .row` 是不存在的，断言会假失败。
    await B.cdp.eval(`document.querySelector('.contacts .back')?.click(); true`)
    await B.cdp.waitFor(`!!document.querySelector('.contacts .row')`, 8000)

    const peerAvatars = await B.cdp.waitFor(
      `(() => {
         const img = document.querySelector('.contacts .row img')
         return img ? img.src.slice(0, 22) : ''
       })()`,
      15000,
    )
    check(
      'B 的联系人列表里 A 的头像变成照片',
      typeof peerAvatars === 'string' && peerAvatars.startsWith('data:image/jpeg'),
      String(peerAvatars),
    )

    /* ===== 链四：切回内置，照片消失 ===== */
    await A.cdp.eval(`document.querySelectorAll('.avatar-pick')[2].click(); true`)
    await sleep(200)
    await A.cdp.eval(`window.__e2e.clickBtn('保存资料')`)
    const savedAgain = await A.cdp.waitFor(`window.__e2e.text('.flash') === '已保存'`, 15000)
    check('A 切回内置头像并保存', !!savedAgain)

    const gone = await B.cdp.waitFor(
      `document.querySelectorAll('.contacts .row img[src^="data:image/jpeg"]').length === 0`,
      15000,
    )
    check('B 侧照片消失，回到内置款', !!gone)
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
