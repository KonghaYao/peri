import { spawn } from 'node:child_process'
import { randomBytes, randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { realpath, stat } from 'node:fs/promises'
import { createServer } from 'node:http'
import { resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { parseArgs } from 'node:util'
import { HttpError, messageOf, errorBody } from './errors.mjs'
import { authorize, readBody, validate } from './http/input.mjs'
import { staticFile } from './http/static.mjs'
import { connectMini, failStartup } from './mini.mjs'
import { createTurns } from './http/turn.mjs'
import { createDot, defaultConfigFile } from './dot.mjs'

const DEFAULT_PORT = 49168
const DEFAULT_DIST = fileURLToPath(new URL('../.nsh/out/Peri/', import.meta.url))

function json(res, data, status = 200) {
  const body = JSON.stringify(data)
  res.writeHead(status, { 'Content-Type': 'application/json; charset=utf-8' })
  res.end(body)
}

async function whileOpen(res, task) {
  const controller = new AbortController()
  const stop = () => controller.abort()
  res.once('close', stop)
  try {
    const result = await task(controller.signal)
    if (!res.destroyed) json(res, result)
  } finally {
    res.off('close', stop)
  }
}

// A native UI never needs the service key, model credentials or database URLs.
export function desktopEnvironment(env = process.env) {
  return Object.fromEntries(Object.entries(env).filter(([name]) =>
    !/^(PERI_|PG|DATABASE_URL$)|(?:KEY|SECRET|PASSWORD|TOKEN)$/i.test(name),
  ))
}

function launcher(desktop, env, onExit) {
  const app = typeof desktop === 'string' ? { file: resolve(desktop), args: [] } : desktop
  const clientEnv = desktopEnvironment(env)
  let running = false
  return async () => {
    if (!app) throw new HttpError(503, '请在启动服务时用 --desktop 指定 Peri 桌面程序路径')
    if (running) throw new HttpError(409, '桌面应用已启动，请切换窗口')
    running = true
    try {
      // Neither the program nor its arguments come from an HTTP request.
      const child = spawn(app.file, app.args, {
        cwd: app.cwd, detached: true, stdio: 'ignore', shell: false, env: clientEnv,
      })
      child.once('exit', (code, signal) => {
        running = false
        onExit?.(code, signal)
      })
      await once(child, 'spawn')
      child.unref()
      return { opened: true }
    } catch (error) {
      running = false
      throw new HttpError(503, '桌面程序启动失败，请检查 --desktop 路径与执行权限（' + error.code + '）')
    }
  }
}

function createApi({ cwd, desktop, transport, turns, dots, instanceId, webSession, launch, miniMode }) {
  let busy = false
  let reading = false
  let dotTask
  return async (req, res) => {
    const method = req.url.slice('/api/'.length)
    const reserve = method === 'send' || method === 'resume'
    if (reserve && (busy || reading)) throw new HttpError(409, '已有请求执行中，请稍后重试')
    if (reserve) reading = true
    let body
    try {
      body = await readBody(req, method === 'send' ? 2 * 1024 * 1024 : 65536)
    } finally {
      if (reserve) reading = false
    }
    if (res.destroyed) return
    validate(method, body)
    switch (method) {
      case 'info':
        // Only an authenticated tab can resume after reload, without storing the pairing code.
        if (req.headers.origin) res.setHeader('X-Peri-Web-Session', webSession)
        return json(res, { cwd, version: '1', backend: 'mini', miniMode, desktop: Boolean(desktop), instanceId, ...await dots.mapping() })
      case 'list':
        // Resolve the mapping after fetching the page, including on refresh.
        return json(res, { ...await transport.list(body), ...await dots.mapping() })
      case 'tools':
        return whileOpen(res, (signal) => transport.tools(body.sessionId, signal))
      case 'load':
      case 'search':
      case 'contains':
      case 'export':
        return whileOpen(res, (signal) => transport[method](body.sessionId, body, signal))
      case 'desktop':
        return json(res, await launch())
      case 'cancel':
      case 'permission':
      case 'answer':
        return json(res, await turns.control(method, body))
    }
    // dot resolves one session per working directory. Concurrent opens wait on
    // the same task instead of creating a second session or failing each other.
    if (method === 'dot') {
      if (!dotTask) {
        if (busy || reading) throw new HttpError(409, 'Peri 正在处理其他请求，请稍后重试')
        busy = true
        dotTask = dots.get().finally(() => {
          busy = false
          dotTask = undefined
        })
      }
      return json(res, await dotTask)
    }
    // Reads are independent. Only session creation and foreground turns share this slot.
    if (busy || reading) throw new HttpError(409, 'Peri 正在处理其他请求，请稍后重试')
    busy = true
    try {
      switch (method) {
        case 'send':
        case 'resume':
          return await turns[method](body, res)
        case 'prepare':
          return await whileOpen(res, (signal) => transport.prepare(body.sessionId, body.title, body.model, {
            signal, creationId: req.headers['idempotency-key'],
          }))
      }
    } finally {
      busy = false
    }
  }
}

export async function startBridge({
  port = DEFAULT_PORT,
  cwd = process.cwd(),
  dist = DEFAULT_DIST,
  env = process.env,
  offline = false,
  signal,
  onDesktopExit,
  desktop,
  dotFile,
  transport,
} = {}) {
  cwd = await realpath(cwd)
  if (!(await stat(cwd)).isDirectory()) throw new Error('--cwd 应指向工作目录')
  if (!Number.isInteger(port) || port < 0 || port > 65535) throw new Error('无效的端口号')
  const pairingCode = randomBytes(18).toString('base64url')
  const webSession = randomBytes(32).toString('base64url')
  const instanceId = randomUUID()
  const launch = launcher(desktop, env, onDesktopExit)
  let host, origin, shutdown, mini, turns, api

  const server = createServer(
    {
      requestTimeout: 30_000,
      headersTimeout: 10_000,
      keepAliveTimeout: 5_000,
      connectionsCheckingInterval: 1000,
      maxHeaderSize: 16384,
    },
    async (req, res) => {
      res.setHeader('Cache-Control', 'no-store')
      res.setHeader('X-Content-Type-Options', 'nosniff')
      res.setHeader('X-Frame-Options', 'DENY')
      res.setHeader('Cross-Origin-Resource-Policy', 'same-origin')
      res.setHeader('Referrer-Policy', 'no-referrer')
      try {
        if (req.headers.host !== host || req.headersDistinct.host?.length !== 1) {
          throw new HttpError(403, '请使用本地服务的完整地址')
        }
        if (!api || shutdown) throw new HttpError(503, '服务尚未就绪或正在关闭')
        if (req.url.startsWith('/api/')) {
          authorize(req, origin, pairingCode, instanceId, webSession)
          await api(req, res)
        } else {
          await staticFile(req, res, dist)
        }
      } catch (error) {
        if (res.destroyed || res.writableEnded) return
        if (res.headersSent) return res.destroy()
        if (!req.readableEnded) res.setHeader('Connection', 'close')
        const conflict = ['PERI_BUSY', 'PERI_SCOPE', 'PERI_SESSION'].includes(error?.code)
        const status = error instanceof HttpError ? error.status
          : conflict ? 409 : error?.code === 'PERI_INVALID' ? 400 : 502
        json(res, errorBody(error), status)
      }
    },
  )
  server.maxConnections = 64
  async function stop() {
    turns?.close()
    const stopped = new Promise((resolve) => server.close(resolve))
    server.closeAllConnections()
    try {
      await Promise.all([stopped, transport?.close()])
    } finally {
      await mini?.close()
    }
  }
  const close = () => (shutdown ??= stop())
  try {
    // Reserve the bridge address before acquiring a database or a desktop.
    server.listen(port, '127.0.0.1')
    await once(server, 'listening')
    host = '127.0.0.1:' + server.address().port
    origin = 'http://' + host
    if (!transport) {
      const { createTransport } = await import('./managed/transport.mjs')
      mini = await connectMini({ env, offline, signal })
      transport = createTransport({ cwd, baseUrl: mini.baseUrl, apiKey: mini.apiKey, fetch: mini.fetch })
    }
    signal?.throwIfAborted()
    turns = createTurns(transport)
    const dots = createDot({ cwd, transport, file: dotFile ?? defaultConfigFile(env) })
    api = createApi({ cwd, desktop, transport, turns, dots, instanceId, webSession, launch, miniMode: mini?.mode ?? 'external' })
    mini?.exited?.then(() => {
      if (shutdown) return
      console.error('托管的 Mini 已退出，请检查 mise run mini logs 后重新启动工作台')
      process.exitCode = 1
      close().catch((error) => console.error(messageOf(error)))
    })
    return { origin, pairingCode, launch, close }
  } catch (error) {
    return failStartup(error, close)
  }
}

function announce({ origin, pairingCode }) {
  console.log('Peri · ' + origin + '/')
  if (process.stderr.isTTY) console.error('本次配对码  ' + pairingCode)
}

export async function runCli(args = process.argv.slice(2), desktop, ready = announce) {
  const { values } = parseArgs({
    args,
    options: {
      port: { type: 'string' },
      cwd: { type: 'string' },
      offline: { type: 'boolean' },
      desktop: { type: 'string' },
      launch: { type: 'boolean' },
      dist: { type: 'string' },
      help: { type: 'boolean' },
    },
  })
  if (values.help) {
    console.log(
      'node bridge/server.mjs [--cwd DIR] [--offline] [--port 49168] [--dist DIR] [--desktop EXE [--launch]]',
    )
    return
  }
  if (values.port !== undefined && !/^\d+$/.test(values.port)) throw new Error('无效的端口号')
  const port = values.port === undefined ? DEFAULT_PORT : Number(values.port)
  if (desktop && (values.desktop || values.launch)) throw new Error('桌面启动器已指定应用程序')
  if (values.launch && !values.desktop) throw new Error('--launch 需要同时指定 --desktop')
  const controller = new AbortController()
  let bridge
  const close = () => {
    controller.abort()
    return bridge?.close().catch((error) => {
      console.error(messageOf(error))
      process.exitCode = 1
    })
  }
  const signals = ['SIGINT', 'SIGTERM', 'SIGHUP']
  for (const event of signals) process.on(event, close)
  try {
    const auto = Boolean(desktop || values.launch)
    bridge = await startBridge({
      ...values, port, desktop: desktop ?? values.desktop, signal: controller.signal,
      onDesktopExit: auto ? (code, signal) => {
        if (code !== 0) {
          console.error('桌面应用未正常退出（' + (signal ?? code) + '），请检查 NSH 桌面运行环境')
          process.exitCode = 1
        }
        close()
      } : undefined,
    })
    if (controller.signal.aborted) return await bridge.close()
    ready({ origin: bridge.origin, pairingCode: bridge.pairingCode })
    if (auto) await bridge.launch()
  } catch (error) {
    for (const event of signals) process.off(event, close)
    if (!controller.signal.aborted || error instanceof AggregateError) {
      return failStartup(error, () => bridge?.close())
    }
    await bridge?.close()
  }
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  runCli().catch((error) => {
    console.error(messageOf(error))
    process.exitCode = 1
  })
}
