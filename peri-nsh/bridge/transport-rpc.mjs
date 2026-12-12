import { spawn } from 'node:child_process'

// ACP v1 on stdio uses one UTF-8 JSON-RPC envelope per line. A long line must
// stay bounded even if a broken process never sends its trailing newline.
const MAX_FRAME = 32 * 1024 * 1024

export function failure(code, message) {
  return Object.assign(new Error(message), { code })
}

function remoteError(method, error) {
  const reason = error?.data?.reason
  const message =
    reason === 'auth_required'
      ? 'Peri 尚未配置模型。请运行 peri --setup 后重启连接。'
      : method + ' · ' + (error?.message || 'ACP 请求失败')
  const result = Object.assign(failure('PERI_RPC', message), { rpcCode: error?.code, reason })
  if (error?.code === -32010 && reason === 'session_cleanup_incomplete') {
    result.cleanupSessionId = error.data.sessionId
  }
  return result
}

function readFrames(receive) {
  const decoder = new TextDecoder('utf-8', { fatal: true })
  let parts = []
  let length = 0
  return (data) => {
    let offset = 0
    while (offset < data.length) {
      const newline = data.indexOf(10, offset)
      const current = data.subarray(offset, newline === -1 ? data.length : newline)
      length += current.length
      if (length > MAX_FRAME) throw failure('PERI_LIMIT', 'ACP 单帧超过 32 MiB')
      parts.push(current)
      if (newline === -1) return
      let frame
      try {
        frame = JSON.parse(decoder.decode(parts.length === 1 ? parts[0] : Buffer.concat(parts, length)))
      } catch {
        // A malformed frame could contain private model output. Never echo it.
        throw failure('PERI_PROTOCOL', 'Peri 返回了无效的 UTF-8 JSON 帧')
      }
      parts = []
      length = 0
      offset = newline + 1
      receive(frame)
    }
  }
}

// One forward request at a time. Reverse requests share the same numeric id
// space, so method dispatch must happen before matching responses by id.
export function openRpc({ command, args, cwd, env }) {
  const child = spawn(command, args, {
    cwd,
    env,
    windowsHide: true,
    shell: false,
    stdio: ['pipe', 'pipe', 'ignore'],
  })
  let sequence = 0
  let pending
  let stopped
  let killTimer
  const closed = new Promise((resolve) => {
    child.once('close', (code, signal) => {
      clearTimeout(killTimer)
      fail(failure('PERI_EXIT', 'Peri 进程已退出（' + (signal ?? code) + '）'))
      resolve()
    })
  })

  function finish(error, result) {
    if (!pending) return
    const item = pending
    pending = undefined
    clearTimeout(item.timer)
    item.done.abort()
    if (error) item.reject(error)
    else item.resolve(result)
  }

  function fail(error) {
    if (stopped) return
    stopped = error
    finish(error)
    child.stdin.end()
    if (child.pid && child.exitCode === null && child.signalCode === null) {
      // Give the host a chance to close its session store before forcing exit.
      killTimer = setTimeout(() => child.kill('SIGKILL'), 2000)
    }
  }

  function write(frame) {
    if (stopped) return
    if (child.stdin.writableLength > MAX_FRAME) {
      fail(failure('PERI_LIMIT', 'Peri 输入积压过多，连接已释放'))
      return
    }
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...frame }) + '\n')
  }

  function receive(frame) {
    if (stopped) return
    if (frame?.jsonrpc !== '2.0') throw failure('PERI_PROTOCOL', 'ACP 帧缺少 JSON-RPC 2.0 标记')
    if (frame.method !== undefined) {
      if (frame.id == null) {
        pending?.notify?.(frame.method, frame.params)
      } else if (frame.method === 'session/request_permission') {
        const item = pending
        const cancel = { outcome: 'cancelled' }
        const respond = (outcome) => write({ id: frame.id, result: { outcome } })
        if (!item?.permission || item.answering) return respond(cancel)
        item.answering = true
        item.permission(frame.params, item.done.signal).then((outcome) => {
          item.answering = false
          respond(item === pending ? outcome : cancel)
        }, fail)
      } else if (frame.method === 'elicitation/create') {
        pending?.notify?.(frame.method, frame.params)
        write({
          id: frame.id,
          result: {
            action: 'cancel',
            _meta: { 'peri.elicitationUnanswered': 'non_interactive_client' },
          },
        })
      } else {
        write({ id: frame.id, error: { code: -32601, message: 'Unsupported client request' } })
      }
      return
    }
    if (!pending || frame.id !== pending.id) return
    if (frame.error) finish(remoteError(pending.method, frame.error))
    else if (frame.result && typeof frame.result === 'object') finish(null, frame.result)
    else throw failure('PERI_PROTOCOL', 'ACP 响应缺少结果')
  }

  const read = readFrames(receive)
  child.stdout.on('data', (bytes) => {
    if (stopped) return
    try {
      read(bytes)
    } catch (error) {
      fail(error)
    }
  })
  child.stdout.on('end', () => fail(failure('PERI_EXIT', 'Peri 已关闭输出流')))
  child.stdout.on('error', fail)
  child.stdin.on('error', fail)
  child.on('error', (error) => {
    if (error.code === 'ENOENT') fail(failure('ENOENT', '找不到 Peri 可执行文件或工作目录'))
    else fail(error)
  })

  function request(method, params, { timeout = 30000, notify, permission } = {}) {
    if (stopped) throw stopped
    if (pending) throw failure('PERI_BUSY', '已有 ACP 请求执行中')
    const id = ++sequence
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => fail(failure('PERI_TIMEOUT', method + ' 超时，连接已释放')), timeout)
      pending = { id, method, resolve, reject, timer, notify, permission, done: new AbortController() }
      try {
        write({ id, method, params })
      } catch (error) {
        fail(error)
      }
    })
  }

  return {
    request,
    closed,
    get stopped() {
      return Boolean(stopped)
    },
    cancel(sessionId) {
      if (!pending) return
      const item = pending
      if (item.method === 'session/prompt') write({ method: 'session/cancel', params: { sessionId } })
      // Setup/config requests have no cancellation method. Allow a short
      // settlement window to preserve the actual session identity.
      if (pending === item) {
        clearTimeout(item.timer)
        item.timer = setTimeout(() => fail(failure('PERI_TIMEOUT', 'Peri 取消超时，连接已释放')), 5000)
      }
    },
    async close() {
      fail(failure('PERI_CLOSED', 'Peri 连接已关闭'))
      await closed
    },
  }
}
