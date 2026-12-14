import { protocolError } from './agents.mjs'
import { liveTool, textOf, userInput } from './projection.mjs'

const frameLimit = 4 * 1024 * 1024
const record = (value) => value !== null && typeof value === 'object' && !Array.isArray(value)

function parseData(event, lines) {
  let data
  try {
    data = JSON.parse(lines.join('\n'))
  } catch (error) {
    throw protocolError(error)
  }
  if (!record(data)) throw protocolError()
  if (event === 'item' && (typeof data.kind !== 'string' || typeof data.itemId !== 'string' ||
      !record(data.payload) || typeof data.source?.agentId !== 'string')) throw protocolError()
  if (data.type === 'agent.session.turn.item.done' && data.item?.role === 'assistant' &&
      (!Array.isArray(data.item.content) || !data.item.content.every(record))) throw protocolError()
  if (['agent.session.turn.completed', 'agent.session.turn.failed'].includes(data.type) &&
      !record(data.turn)) throw protocolError()
  return data
}

// LF never occurs inside another UTF-8 code point. Scan only new bytes and
// bound every unfinished line and complete frame before decoding or parsing.
export async function* events(body) {
  const decoder = new TextDecoder('utf-8', { fatal: true })
  let event, id
  let pending = '', frameBytes = 0
  const lines = []
  for await (const bytes of body) {
    let offset = 0
    while (offset < bytes.length) {
      const lf = bytes.indexOf(10, offset)
      const end = lf < 0 ? bytes.length : lf + 1
      frameBytes += end - offset
      if (frameBytes > frameLimit) throw protocolError()
      try {
        pending += decoder.decode(bytes.subarray(offset, end), { stream: true })
      } catch (error) {
        throw protocolError(error)
      }
      if (lf < 0) break
      offset = end
      const line = pending.slice(0, pending.endsWith('\r\n') ? -2 : -1)
      pending = ''
      if (!line) {
        if (lines.length) yield { event, id, data: parseData(event, lines) }
        lines.length = 0
        frameBytes = 0
        event = id = undefined
      } else if (line.startsWith('event:')) event = line.slice(6).trim()
      else if (line.startsWith('id:')) id = line.slice(3).trim()
      else if (line.startsWith('data:')) lines.push(line.slice(5).trimStart())
    }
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
    if (userInput(row)) {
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
