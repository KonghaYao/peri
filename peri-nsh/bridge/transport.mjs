import { createActions } from './actions.mjs'
import { createAgentClient, protocolError } from './agents.mjs'
import { events, observeTurn } from './events.mjs'
import { HttpError } from './http-input.mjs'
import { createHistory } from './history.mjs'
import { assistant, isActive, toolsFor, turnCursor, usageOf } from './projection.mjs'

function input(text) {
  return {
    type: 'agent.session.input.message',
    input: [{ type: 'message', role: 'user', content: [{ type: 'input_text', text }] }],
  }
}

function finish(sessionId, turn, text, onEvent) {
  const usage = usageOf(turn.usage)
  if (usage) onEvent({ type: 'usage', ...usage })
  if (turn.status === 'failed') throw new HttpError(502, 'Mini 回合执行失败，请检查模型和服务状态', 'TURN_FAILED')
  if (!['completed', 'cancelled'].includes(turn.status)) throw protocolError()
  return { sessionId, text, stopReason: turn.status === 'cancelled' ? 'cancelled' : 'end_turn' }
}

// A gap can swallow the terminal event. The persisted turn and its own items
// are authoritative even if a subsequent turn is already in progress.
async function recover(client, sessionId, turn, after, signal, onEvent) {
  const items = []
  for await (const page of client.pages(sessionId, 'items', signal, after)) {
    for (const item of page.data) {
      if (item.turn_id === turn.id) items.push(item)
    }
  }
  const reply = assistant(items)
  if (reply.thought) onEvent({ type: 'thought', text: reply.thought, replace: true })
  for (const tool of reply.tools ?? []) onEvent({ type: 'tool', phase: 'end', ...tool })
  if (reply.plan) onEvent({ type: 'plan', entries: reply.plan })
  return finish(sessionId, turn, reply.text, onEvent)
}

async function run(client, resume, { sessionId, turnId: token, text, onEvent, onControl, signal }) {
  const session = await client.get(sessionId, signal)
  let after = session.lastItemSeq
  let turnId = token
  let stream, timer, cancelProbe
  // An aborted HTTP reader stops consuming SSE, but does not send a cancel
  // event. The operator may reconnect to this very same accepted turn.
  function open(cursor) {
    stream = new AbortController()
    return client.stream(sessionId, AbortSignal.any([signal, stream.signal]), cursor)
  }
  function refreshIn(ms) {
    clearTimeout(timer)
    timer = setTimeout(() => stream.abort(), ms)
  }
  try {
    let body, existing = false
    if (resume) {
      const turn = await client.turn(sessionId, turnId, signal)
      after = await turnCursor(client, sessionId, turnId, signal)
      if (!isActive(turn)) {
        onEvent({ type: 'session', sessionId })
        return await recover(client, sessionId, turn, after, signal, onEvent)
      }
    } else {
      // Tail before POST so even an immediately responding model is visible.
      body = await open()
      const ack = await client.post(sessionId, input(text), token, signal).catch((error) => {
        // A lookup failure or a missing receipt is never proof of rejection.
        if (error instanceof HttpError && [400, 409, 413, 422].includes(error.status)) {
          throw new HttpError(error.status, error.message, 'INPUT_REJECTED', { cause: error })
        }
        throw error
      })
      if (!ack?.accepted || ack.mode !== 'turn' || !/^[0-9a-f-]{36}$/i.test(ack.inputId) ||
          (/^[0-9a-f-]{36}$/i.test(token) && ack.inputId !== token)) throw protocolError()
      turnId = 'turn_input_' + ack.inputId
      if (ack.disposition === 'existing') {
        existing = true
        stream.abort()
        body = undefined
        after = await turnCursor(client, sessionId, turnId, signal)
      } else if (ack.disposition !== 'inserted') throw protocolError()
    }

    const observer = observeTurn({ sessionId, turnId, onEvent, after })
    const actions = createActions({
      client, sessionId, turnId, signal, onEvent,
      // Queued cancellation can finish without a terminal frame. Unrelated
      // stream traffic must not delay this probe by resetting the idle timer.
      onCancel() {
        if (stream && !stream.signal.aborted && !cancelProbe) {
          cancelProbe = setTimeout(() => stream.abort(), 400)
        }
      },
    })
    onControl(actions.control)
    onEvent({ type: 'session', sessionId, ...(existing && { existing }) })

    for (let attempt = 0; attempt < 3; attempt++) {
      if (!body) {
        body = await open(observer.cursor())
        const turn = await client.turn(sessionId, turnId, signal)
        if (!isActive(turn)) return await recover(client, sessionId, turn, after, signal, onEvent)
        actions.update(await client.get(sessionId, signal))
      }
      refreshIn(45_000)
      try {
        for await (const frame of events(body)) {
          signal.throwIfAborted()
          refreshIn(45_000)
          if (frame.event === 'gap') break
          if (frame.event === 'heartbeat') {
            const turn = await client.turn(sessionId, turnId, signal)
            if (!isActive(turn)) return await recover(client, sessionId, turn, after, signal, onEvent)
          } else if (frame.data.type === 'agent.session.requires_action' && frame.data.session?.id === sessionId) {
            // Replayed prompts may have already been answered by another reader.
            actions.update(await client.get(sessionId, signal))
          } else {
            const terminal = observer.accept(frame)
            if (terminal) return finish(sessionId, terminal, observer.text(), onEvent)
          }
        }
      } catch (error) {
        signal.throwIfAborted()
        if (error instanceof HttpError || (!stream.signal.aborted && !(error instanceof TypeError))) throw error
      } finally {
        clearTimeout(timer)
        clearTimeout(cancelProbe)
        cancelProbe = undefined
        stream.abort()
        body = undefined
      }
      const turn = await client.turn(sessionId, turnId, signal)
      if (!isActive(turn)) return await recover(client, sessionId, turn, after, signal, onEvent)
      if (attempt < 2) onEvent({ type: 'status', text: '正在重新连接 Mini…' })
    }
    throw new HttpError(502, '事件流已断开，回合可能仍在执行，请重新打开会话')
  } finally {
    clearTimeout(timer)
    clearTimeout(cancelProbe)
    stream?.abort()
  }
}

export function createTransport(config) {
  const client = createAgentClient(config)
  const history = createHistory(client)
  return {
    prepare: client.prepare,
    list: client.list,
    load: history.load,
    search: history.search,
    contains: history.contains,
    export: history.export,
    tools: (id, signal) => toolsFor(client, id, signal),
    send: (prompt) => run(client, false, prompt),
    resume: (prompt) => run(client, true, prompt),
    close() {
      client.close()
      history.clear()
    },
  }
}
