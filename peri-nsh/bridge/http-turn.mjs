import { randomUUID } from 'node:crypto'
import { HttpError, errorBody } from './http-input.mjs'

// Duplicate HTTP delivery must never submit the same prompt twice. Keep only
// recent turn ids in this process. ACP v1 has no durable replay guarantee.
export function createTurns(transport) {
  const used = new Set()
  let current

  function control(method, body) {
    if (current?.turnId !== body.turnId) throw new HttpError(409, '此轮对话已结束')
    if (method === 'permission') current.answer(body)
    else current.stop()
    return { ok: true }
  }

  async function send({ turnId, ...prompt }, res) {
    if (used.has(turnId)) throw new HttpError(409, '本轮消息已提交，请刷新会话')
    used.add(turnId)
    if (used.size > 4096) used.delete(used.values().next().value)

    const controller = new AbortController()
    const { signal } = controller
    let question
    function stop() {
      controller.abort()
    }
    function answer({ requestId, optionId }) {
      if (question?.id !== requestId || signal.aborted || res.destroyed) {
        throw new HttpError(409, '审批请求已结束')
      }
      if (optionId !== null && !question.offered.has(optionId)) {
        throw new HttpError(400, '无效的审批选项')
      }
      question.finish(optionId)
    }
    current = { turnId, answer, stop }
    res.once('close', stop)

    function onEvent(event) {
      if (signal.aborted || res.destroyed || res.writableEnded) return
      // onEvent is synchronous. Stop the turn if a consumer cannot keep
      // up, so a stalled tab cannot accumulate unbounded pending writes.
      if (res.writableLength > 4 * 1024 * 1024) {
        controller.abort(new Error('客户端读取过慢，本轮已停止'))
        return
      }
      res.write(JSON.stringify(event) + '\n')
    }

    async function onPermission({ title, options, input, signal: done = AbortSignal.timeout(120_000) }) {
      if (question || signal.aborted || done.aborted) return null
      const requestId = randomUUID()
      return new Promise((resolve) => {
        const dismiss = () => {
          finish(null)
          if (done.reason?.name === 'TimeoutError') {
            onEvent({ type: 'status', text: '审批超时，已拒绝本次操作', requestId })
          }
        }
        function finish(value) {
          done.removeEventListener('abort', dismiss)
          signal.removeEventListener('abort', dismiss)
          question = undefined
          resolve(value)
        }
        // Bind this answer to the exact choices sent to the UI. A later
        // mutation of the adapter's options must not add an approval.
        question = { id: requestId, offered: new Set(options.map((option) => option.id)), finish }
        done.addEventListener('abort', dismiss, { once: true })
        signal.addEventListener('abort', dismiss, { once: true })
        onEvent({ type: 'permission', requestId, title, options, input })
      })
    }

    try {
      res.writeHead(200, { 'Content-Type': 'application/x-ndjson; charset=utf-8' })
      res.flushHeaders()
      const result = await transport.send({ ...prompt, onEvent, onPermission, signal })
      signal.throwIfAborted()
      res.end(JSON.stringify({ ...result, type: 'done' }) + '\n')
    } catch (error) {
      if (res.destroyed || res.writableEnded) return
      const terminal =
        signal.aborted && signal.reason.name === 'AbortError'
          ? { type: 'error', code: 'cancelled', error: '已停止' }
          : { type: 'error', ...errorBody(signal.aborted ? signal.reason : error) }
      res.end(JSON.stringify(terminal) + '\n')
    } finally {
      question?.finish(null)
      res.off('close', stop)
      current = undefined
    }
  }

  return {
    send,
    control,
    close() {
      current?.stop()
    },
  }
}
