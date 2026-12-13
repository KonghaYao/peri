import { createHash } from 'node:crypto'
import { HttpError, errorBody } from './http-input.mjs'

// One HTTP reader owns the controls for a turn. Disconnecting a reader must
// leave a durable Mini turn resumable. Only an explicit cancel reaches Mini.
export function createTurns(transport) {
  const inputs = new Map()
  let current

  async function control(method, body) {
    const reader = current
    // A stop click during subscription must target the accepted turn only.
    if (method === 'cancel' && reader?.turnId === body.turnId && !reader.handle) {
      await reader.ready.promise
    }
    if (reader !== current || reader?.turnId !== body.turnId || !reader.handle || reader.controller.signal.aborted) {
      throw new HttpError(409, '此轮对话尚未就绪或已结束')
    }
    await reader.handle(method, body)
    return { ok: true }
  }

  async function stream(method, body, res) {
    if (current) throw new HttpError(409, '已有回合正在读取')
    if (method === 'send') {
      // A disconnected reader cannot know whether Mini committed the input.
      // Let Mini replay its durable receipt, even if the first reader saw done.
      const digest = createHash('sha256').update(JSON.stringify([body.sessionId, body.text])).digest('hex')
      if (inputs.has(body.turnId) && inputs.get(body.turnId) !== digest) {
        throw new HttpError(409, '消息标识已用于其他会话或内容')
      }
      inputs.set(body.turnId, digest)
      if (inputs.size > 4096) inputs.delete(inputs.keys().next().value)
    }
    const controller = new AbortController()
    const reader = { turnId: body.turnId, controller, ready: Promise.withResolvers() }
    current = reader
    const stop = () => controller.abort()
    res.once('close', stop)

    function onEvent(event) {
      if (controller.signal.aborted || res.destroyed || res.writableEnded) return
      if (res.writableLength > 4 * 1024 * 1024) {
        controller.abort(new Error('客户端读取过慢，请重新打开会话'))
        return
      }
      res.write(JSON.stringify(event) + '\n')
    }

    try {
      res.writeHead(200, { 'Content-Type': 'application/x-ndjson; charset=utf-8' })
      res.flushHeaders()
      const result = await transport[method]({
        ...body, onEvent, signal: controller.signal,
        onControl(handle) {
          reader.handle = handle
          reader.ready.resolve()
        },
      })
      controller.signal.throwIfAborted()
      res.end(JSON.stringify({ ...result, type: 'done' }) + '\n')
    } catch (error) {
      if (res.destroyed || res.writableEnded) return
      const detail = controller.signal.reason || error
      res.end(JSON.stringify({ type: 'error', ...errorBody(detail) }) + '\n')
    } finally {
      res.off('close', stop)
      // A terminal frame can win the race with the HTTP 202 for a control.
      // Let that in-flight acknowledgement finish, even after res.end().
      current = undefined
      reader.ready.resolve()
    }
  }

  return {
    send: (body, res) => stream('send', body, res),
    resume: (body, res) => stream('resume', body, res),
    control,
    close() { current?.controller.abort() },
  }
}
