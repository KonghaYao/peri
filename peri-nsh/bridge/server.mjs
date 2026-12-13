import { spawn } from 'node:child_process'
import { randomBytes, randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { realpath, stat } from 'node:fs/promises'
import { createServer } from 'node:http'
import { resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { parseArgs } from 'node:util'
import { HttpError, authorize, readBody, messageOf, errorBody, validate } from './http-input.mjs'
import { staticFile } from './http-static.mjs'
import { createTurns } from './http-turn.mjs'
import { createDot, defaultConfigFile } from './dot.mjs'

const DEFAULT_PORT = 49168
const DEFAULT_DIST = fileURLToPath(new URL('../.nsh/out/Peri/', import.meta.url))

function json(res, data, status = 200) {
  const body = JSON.stringify(data)
  res.writeHead(status, { 'Content-Type': 'application/json; charset=utf-8' })
  res.end(body)
}

function launcher(desktop) {
  const file = desktop && resolve(desktop)
  let running = false
  return async () => {
    if (!file) throw new HttpError(503, '请在启动服务时用 --desktop 指定 Peri 桌面程序路径')
    if (running) throw new HttpError(409, '桌面应用已启动，请切换窗口')
    running = true
    try {
      // Neither the program nor its arguments come from an HTTP request.
      const child = spawn(file, [], { detached: true, stdio: 'ignore', shell: false })
      child.once('exit', () => {
        running = false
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

function createApi({ cwd, desktop, transport, turns, dots, instanceId, launch }) {
  let busy = false
  let reading = false
  let dotTask
  return async (req, res) => {
    const method = req.url.slice('/api/'.length)
    const send = method === 'send'
    const reserve = send || method === 'installations' || method === 'configurePlugin'
    if (reserve && (busy || reading)) throw new HttpError(409, '已有请求执行中，请稍后重试')
    if (reserve) reading = true
    let body
    try {
      body = await readBody(req, send ? 12 * 1024 * 1024 : 65536)
    } finally {
      if (reserve) reading = false
    }
    if (res.destroyed) return
    validate(method, body)
    switch (method) {
      case 'info': {
        // The saved dot id lets the client keep that session out of project
        // ownership. A broken config must not block the rest of the workbench;
        // opening dot reports it in full.
        let dotSessionId = ''
        try {
          dotSessionId = await dots.saved()
        } catch {}
        return json(res, { cwd, version: '1', desktop: Boolean(desktop), instanceId, dotSessionId })
      }
      case 'desktop':
        return json(res, await launch())
      case 'cancel':
      case 'permission':
        return json(res, turns.control(method, body))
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
    // Only a single ACP action owns the stdio connection at a time.
    // A cancellation or approval above must still be able to reach it.
    if (busy || reading) throw new HttpError(409, 'Peri 正在处理其他请求，请稍后重试')
    busy = true
    try {
      switch (method) {
        case 'send':
          return await turns.send(body, res)
        case 'list':
          return json(res, await transport.list(body))
        case 'plugins':
          return json(res, await transport.plugins(body.sessionId))
        case 'mcp':
          // MCP is scoped to an open session. A read must not create one.
          if (!body.sessionId) throw new HttpError(409, '请先准备会话，再查询 MCP 服务器', 'PERI_SESSION')
          return json(res, await transport.mcp(body.sessionId))
        case 'installations':
          return json(res, await transport.installations(body.sessionId))
        case 'configurePlugin':
          return json(res, await transport.setPlugin(body))
        case 'load':
          // A dot id saved by this bridge is trusted even before its first
          // message; an empty session is absent from `session/list`.
          if (await dots.matches(body.sessionId))
            await (transport.restore ?? transport.prepare)(body.sessionId)
          return json(res, await transport.load(body.sessionId))
        case 'prepare':
          if (await dots.matches(body.sessionId))
            return json(res, await (transport.restore ?? transport.prepare)(body.sessionId))
          return json(res, await transport.prepare(body.sessionId))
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
  peri = 'peri',
  desktop,
  dotFile,
  transport,
} = {}) {
  cwd = await realpath(cwd)
  if (!(await stat(cwd)).isDirectory()) throw new Error('--cwd 应指向工作目录')
  if (!Number.isInteger(port) || port < 0 || port > 65535) throw new Error('无效的端口号')
  if (!transport) {
    const { createTransport } = await import('./transport.mjs')
    transport = createTransport({ cwd, command: /[\\/]/.test(peri) ? resolve(peri) : peri })
  }
  const pairingCode = randomBytes(18).toString('base64url')
  const instanceId = randomUUID()
  const turns = createTurns(transport)
  const dots = createDot({ cwd, transport, file: dotFile ?? defaultConfigFile() })
  const launch = launcher(desktop)
  const api = createApi({ cwd, desktop, transport, turns, dots, instanceId, launch })
  let host, origin, shutdown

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
        if (shutdown) throw new HttpError(503, '服务正在关闭')
        if (req.url.startsWith('/api/')) {
          authorize(req, origin, pairingCode, instanceId)
          await api(req, res)
        } else {
          await staticFile(req, res, dist)
        }
      } catch (error) {
        if (res.destroyed || res.writableEnded) return
        if (res.headersSent) return res.destroy()
        if (!req.readableEnded) res.setHeader('Connection', 'close')
        const missingSession =
          req.url === '/api/mcp' &&
          error?.code === 'PERI_RPC' &&
          (error?.reason === 'session_not_found' || error?.rpcCode === -32001)
        // A session known to the workspace may not be open in this host process.
        // Report that state without echoing any server URL or creating a session.
        const reported = missingSession
          ? new HttpError(409, '该会话尚未在 Peri 中打开，请先发送一条消息，再查看 MCP 服务器', 'PERI_SESSION')
          : error
        const conflict =
          ['PERI_BUSY', 'PERI_SCOPE', 'PERI_SESSION'].includes(reported?.code) ||
          (req.url === '/api/configurePlugin' && reported?.code === 'PERI_INVALID')
        const status = reported instanceof HttpError ? reported.status : conflict ? 409 : 502
        json(res, errorBody(reported), status)
      }
    },
  )
  server.maxConnections = 64
  try {
    server.listen(port, '127.0.0.1')
    await once(server, 'listening')
  } catch (error) {
    await transport.close()
    throw error
  }
  host = '127.0.0.1:' + server.address().port
  origin = 'http://' + host
  async function stop() {
    turns.close()
    const stopped = new Promise((resolve) => server.close(resolve))
    server.closeAllConnections()
    await Promise.all([stopped, transport.close()])
  }
  return {
    origin,
    pairingCode,
    launch,
    close() {
      return (shutdown ??= stop())
    },
  }
}

export async function runCli(args = process.argv.slice(2)) {
  const { values } = parseArgs({
    args,
    options: {
      port: { type: 'string' },
      cwd: { type: 'string' },
      peri: { type: 'string' },
      desktop: { type: 'string' },
      launch: { type: 'boolean' },
      dist: { type: 'string' },
      help: { type: 'boolean' },
    },
  })
  if (values.help) {
    console.log(
      'node bridge/server.mjs [--cwd DIR] [--peri EXE] [--port 49168] [--dist DIR] [--desktop EXE [--launch]]',
    )
    return
  }
  if (values.port !== undefined && !/^\d+$/.test(values.port)) throw new Error('无效的端口号')
  const port = values.port === undefined ? DEFAULT_PORT : Number(values.port)
  if (values.launch && !values.desktop) throw new Error('--launch 需要同时指定 --desktop')
  const bridge = await startBridge({ ...values, port })
  console.log('Peri · ' + bridge.origin + '/')
  if (process.stderr.isTTY) console.error('桌面配对码  ' + bridge.pairingCode)
  const close = () =>
    bridge.close().catch((error) => {
      console.error(messageOf(error))
      process.exitCode = 1
    })
  for (const event of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(event, close)
  if (values.launch) {
    try {
      await bridge.launch()
    } catch (error) {
      await bridge.close()
      throw error
    }
  }
}

if (process.argv[1] && pathToFileURL(process.argv[1]).href === import.meta.url) {
  runCli().catch((error) => {
    console.error(messageOf(error))
    process.exitCode = 1
  })
}
