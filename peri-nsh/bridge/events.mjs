import { protocolError } from './agents.mjs'
import { liveTool, textOf } from './projection.mjs'

// Axum emits one JSON document per SSE event. Frame boundaries need not
// coincide with fetch chunks or UTF-8 character boundaries.
export async function* events(body) {
  const decoder = new TextDecoder('utf-8', { fatal: true })
  let buffer = ''
  for await (const bytes of body) {
    buffer += decoder.decode(bytes, { stream: true })
    let boundary
    while ((boundary = /\r?\n\r?\n/.exec(buffer))) {
      const frame = buffer.slice(0, boundary.index)
      buffer = buffer.slice(boundary.index + boundary[0].length)
      let event, id
      const lines = []
      for (const line of frame.split(/\r?\n/)) {
        if (line.startsWith('event:')) event = line.slice(6).trim()
        if (line.startsWith('id:')) id = line.slice(3).trim()
        if (line.startsWith('data:')) lines.push(line.slice(5).trimStart())
      }
      if (!lines.length) continue
      let data
      try {
        data = JSON.parse(lines.join('\n'))
      } catch {
        throw protocolError()
      }
      yield { event, id, data }
    }
    if (buffer.length > 4 * 1024 * 1024) throw protocolError()
  }
}

// Live chunks and the full replay of an item have distinct event IDs. A
// completion replaces that item's accumulated text; emit only the new suffix.
function fragments(type, onEvent) {
  const items = new Map()
  function put(id, text, full = false) {
    if (!id || typeof text !== 'string') return
    const previous = items.get(id) || ''
    const separator = !items.has(id) && items.size ? '\n\n' : ''
    items.set(id, full ? text : previous + text)
    if (full && !text.startsWith(previous)) {
      if (type === 'thought') onEvent({ type, text: [...items.values()].join('\n\n'), replace: true })
      return
    }
    const delta = full ? text.slice(previous.length) : text
    if (delta) onEvent({ type, text: separator + delta })
  }
  return { put, value: () => [...items.values()].join('\n\n') }
}

export function observeTurn({ sessionId, turnId, onEvent, after }) {
  const messages = fragments('delta', onEvent)
  const thoughts = fragments('thought', onEvent)
  const tools = new Map()
  let cursor = after
  let belongs = false
  // Raw tool/thought frames carry no turn id. Accept only inside this
  // turn's root user boundary on its own session-specific stream.
  function item(row, id) {
    if (row.source?.agentId !== 'root' || row.payload?.recovered) return
    if (row.kind === 'message' && row.payload?.role === 'user') {
      belongs = row.itemId === turnId.replace(/^turn_/, 'itim_')
    }
    if (!belongs) return
    if (id && String(row.seq) === id && Number.isSafeInteger(row.seq)) {
      if (row.seq <= cursor) return
      cursor = row.seq
    }
    if (row.truncated) {
      onEvent({ type: 'status', text: 'Mini 已截断过大的条目' })
    } else if (row.kind === 'thought') {
      thoughts.put(row.itemId, row.payload.text, row.payload.complete === true)
    } else if (row.kind === 'message' && row.payload.role === 'assistant' && row.payload.complete) {
      messages.put(row.itemId, row.payload.text, true)
    } else if (row.kind.startsWith('tool_')) {
      const tool = liveTool(tools, row)
      if (!tool) return
      onEvent(tool)
      if (tool.todos && row.kind === 'tool_call') onEvent({ type: 'plan', entries: tool.todos })
    }
  }

  function accept({ event, data, id }) {
    if (event === 'item') return item(data, id)
    if (data.session_id !== sessionId || data.turn_id !== turnId) return
    if (data.turn && (data.turn.id !== turnId || data.turn.session_id !== sessionId)) throw protocolError()
    switch (data.type) {
      case 'agent.session.turn.created':
      case 'agent.session.turn.in_progress':
        belongs = true
        break
      case 'agent.session.turn.output_text.delta':
        messages.put(data.item_id, data.delta, /^evt_item_\d+_text_delta$/.test(data.event_id))
        break
      case 'agent.session.turn.output_text.done':
        messages.put(data.item_id, data.text, true)
        break
      case 'agent.session.turn.item.done':
        if (data.item?.role === 'assistant' && data.item.turn_id === turnId) {
          messages.put(data.item.id, textOf(data.item.content), true)
        }
        break
      case 'agent.session.turn.failed':
      case 'agent.session.turn.completed':
        return data.turn
    }
  }
  return { accept, cursor: () => cursor, text: messages.value }
}
