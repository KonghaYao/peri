// This module runs exclusively in the Node host. Neither the Mini key nor the
// process handle crosses the local web/desktop boundary.
import { spawn } from 'node:child_process'
import { constants } from 'node:fs'
import { lstat, open } from 'node:fs/promises'
import { request } from 'node:http'
import { Readable } from 'node:stream'
import { homedir } from 'node:os'
import { dirname, isAbsolute, join } from 'node:path'
import { setTimeout as wait } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'

const supervisor = fileURLToPath(new URL('../../scripts/mini.py', import.meta.url))
const local = 'http://127.0.0.1:8080'
const startupFailure = 'Mini 启动失败，请检查 Python 3、Peri 配置和端口，在仓库根目录运行 mise run mini preflight 和 mise run mini logs'

function endpoint(value) {
  const match = /^http:\/\/127\.0\.0\.1:([1-9]\d{0,4})\/?$/.exec(value)
  if (!match || Number(match[1]) > 65535) {
    throw new Error('PERI_NSH_MINI_URL 必须是 http://127.0.0.1:端口，不能包含路径、凭据或查询参数')
  }
  return new URL(value).origin
}

function key(value) {
  if (!/^[!-~]{16,}$/.test(value ?? '')) throw new Error('请提供有效的 PERI_SWARM_API_KEY')
  return value
}

async function privateFile(root, name) {
  const dir = await lstat(root)
  const uid = process.getuid()
  if (!dir.isDirectory() || dir.uid !== uid || (dir.mode & 0o022)) throw new Error('请检查 Mini 数据目录权限')
  const file = await open(join(root, name), constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)
  try {
    const info = await file.stat()
    if (!info.isFile() || info.nlink !== 1 || info.uid !== uid || (info.mode & 0o777) !== 0o600 || info.size > 65536) {
      throw new Error('Mini 状态文件应由当前用户持有且权限为 0600')
    }
    return await file.readFile('utf8')
  } finally {
    await file.close()
  }
}

async function identity(root) {
  try {
    const state = JSON.parse(await privateFile(root, 'supervisor.json'))
    if (typeof state.run !== 'string' || !state.run || !Number.isSafeInteger(state.pid) || state.pid <= 0) {
      throw new Error()
    }
    return state
  } catch (error) {
    if (error.code === 'ENOENT') return
    throw new Error('无法验证 Mini 实例，请检查 supervisor.json 及目录权限')
  }
}

async function savedKey(root) {
  const entries = (await privateFile(root, 'env')).split(/\r?\n/).filter((s) => s.startsWith('PERI_SWARM_API_KEY='))
  const invalid = new Error('无法读取 Mini 服务密钥')
  if (entries.length !== 1) throw invalid
  // Match mini.py's single shlex word without evaluating shell expressions.
  const raw = entries[0].slice('PERI_SWARM_API_KEY='.length).replace(/^[ \t]+|[ \t]+$/g, '')
  let value = '', quote = ''
  for (let i = 0; i < raw.length; i++) {
    const c = raw[i]
    if (!quote && (c === "'" || c === '"')) quote = c
    else if (quote === c) quote = ''
    else if (c === '\\' && quote !== "'") {
      if (++i >= raw.length) throw invalid
      if (quote === '"' && !['"', '\\'].includes(raw[i])) value += '\\'
      value += raw[i]
    } else value += c
  }
  if (quote) throw invalid
  return key(value)
}

// Preserve the original diagnosis even if the supervisor also fails to drain.
export async function failStartup(error, close) {
  try {
    await close()
  } catch (cleanup) {
    throw new AggregateError([error, cleanup], error.message + '。清理失败，' + cleanup.message, { cause: error })
  }
  throw error
}

// Global fetch can honor HTTP_PROXY even for loopback. Use a direct HTTP
// connection with no redirects, retaining the web-stream API for Mini SSE.
function direct(url, { method = 'GET', signal, headers, body } = {}) {
  return new Promise((resolve, reject) => {
    const req = request(url, { method, signal, headers, agent: false }, (res) => {
      const status = res.statusCode
      try {
        if (status >= 300 && status < 400) throw new Error('Mini 不允许重定向')
        const empty = status === 204 || status === 205
        if (empty) res.resume()
        resolve(new Response(empty ? null : Readable.toWeb(res), { status, headers: res.headers }))
      } catch (error) {
        res.destroy()
        reject(error)
      }
    })
    req.once('error', reject)
    req.end(body)
  })
}

async function probe(instance, signal, send) {
  const { baseUrl, apiKey } = instance
  const options = { redirect: 'error', signal: AbortSignal.any([signal, AbortSignal.timeout(5000)]) }
  try {
    const response = await send(baseUrl + '/healthz', options)
    if (!response.ok) {
      await response.body?.cancel()
      throw new Error()
    }
    const chunks = []
    let size = 0
    for await (const chunk of response.body) {
      size += chunk.byteLength
      if (size > 4096) throw new Error()
      chunks.push(chunk)
    }
    if (JSON.parse(Buffer.concat(chunks).toString()).status !== 'ok') throw new Error()
  } catch {
    signal.throwIfAborted()
    throw new Error('无法连接本机 Mini，请检查网关地址和 /healthz')
  }
  // /healthz is unauthenticated. A read-only list request also checks that the
  // gateway accepts this credential and speaks the Managed Agents contract.
  await instance.verify?.()
  let response
  try {
    response = await send(baseUrl + '/v1/agents/sessions?limit=1', {
      ...options,
      headers: { Authorization: 'Bearer ' + apiKey, 'OpenAI-Beta': 'agents=v1', 'x-peri-swarm-expect': '1' },
    })
    await response.body?.cancel()
  } catch {
    signal.throwIfAborted()
    throw new Error('Mini 会话接口暂不可用，请检查网关和存储状态')
  }
  if ([401, 403].includes(response.status)) throw new Error('Mini 拒绝了 PERI_SWARM_API_KEY，请核对服务端凭据')
  if (!response.ok || response.headers.get('x-peri-swarm-contract') !== '1') {
    throw new Error('当前地址不是兼容的 Mini 网关，请核对服务版本')
  }
}

function foreground(env, offline) {
  return spawn('python3', ['-E', '-B', supervisor, 'up', ...(offline ? ['--offline'] : [])], {
    cwd: dirname(supervisor),
    env,
    detached: true,
    // The Python supervisor keeps private, redacted logs. Never relay arbitrary
    // child output to either the desktop process or the HTTP client.
    stdio: 'ignore',
    shell: false,
  })
}

async function managed(env, offline, signal) {
  const root = env.PERI_MINI_DATA || join(env.HOME || homedir(), '.local/state/peri-mini')
  if (!isAbsolute(root)) throw new Error('PERI_MINI_DATA 必须是绝对路径')
  if (process.platform === 'win32') throw new Error('Windows 请用 PERI_NSH_MINI_URL 接入已运行的 Mini')
  const previous = await identity(root)
  signal.throwIfAborted()
  const child = foreground({ ...env, PERI_MINI_DATA: root }, offline)
  const exit = new Promise((resolve) => {
    child.once('error', () => resolve(-1))
    child.once('exit', (code) => resolve(code ?? -1))
  })
  let ended
  exit.then((code) => { ended = code })
  async function stop() {
    if (!child.pid) return
    // The handle is always our foreground process. Never signal a PID read
    // from disk, or issue a global down that could stop a replacement.
    if (ended === undefined) child.kill('SIGTERM')
    const timer = new AbortController()
    try {
      const result = await Promise.race([
        exit,
        wait(135_000, null, { signal: timer.signal }).then(() => {
          child.unref()
          throw new Error('Mini 仍在排空，请检查 mise run mini status 和 mise run mini logs')
        }),
      ])
      if (result !== 0) {
        throw new Error('Mini 主管进程异常退出（' + (child.signalCode ?? result) + '），请检查 mise run mini status 和 mise run mini logs')
      }
    } finally {
      timer.abort()
    }
  }
  try {
    // mini.py up holds a directory lock. An already healthy instance causes
    // the new command to exit 0 without taking ownership.
    const deadline = AbortSignal.any([signal, AbortSignal.timeout(900_000)])
    while (true) {
      deadline.throwIfAborted()
      if (ended !== undefined && ended !== 0) throw new Error(startupFailure)
      const state = await identity(root)
      const owned = state?.pid === child.pid && state?.run !== previous?.run && ended === undefined
      if (state?.phase === 'ready' && (owned || ended === 0)) {
        const apiKey = await savedKey(root)
        async function verify() {
          const current = await identity(root)
          if (current?.phase !== 'ready' || current.run !== state.run || current.pid !== state.pid ||
              (owned && ended !== undefined)) {
            throw new Error('Mini 实例已变化，请重启本机工作台')
          }
        }
        await verify()
        return { baseUrl: local, apiKey, mode: 'managed', verify, close: stop, exited: owned ? exit : undefined }
      }
      if (ended === 0) throw new Error(startupFailure)
      await wait(200, null, { signal: deadline })
    }
  } catch (error) {
    return failStartup(error, stop)
  }
}

export async function connectMini({
  env = process.env, offline = false, signal = new AbortController().signal, send = direct,
} = {}) {
  signal.throwIfAborted()
  const url = env.PERI_NSH_MINI_URL
  if (url !== undefined && offline) throw new Error('--offline 仅用于托管 Mini')
  const instance = url === undefined
    ? await managed(env, offline, signal)
    : { baseUrl: endpoint(url), apiKey: key(env.PERI_SWARM_API_KEY), mode: 'external', async close() {} }
  try {
    await probe(instance, signal, send)
    await instance.verify?.()
    return {
      ...instance,
      async fetch(input, options) {
        if (new URL(input).origin !== new URL(instance.baseUrl).origin) throw new Error('Mini 请求地址不合法')
        await instance.verify?.()
        return send(input, { ...options, redirect: 'error' })
      },
    }
  } catch (error) {
    return failStartup(error, instance.close)
  }
}
