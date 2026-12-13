import { protocolError } from './agents.mjs'

const toolKinds = new Map([
  ['Read', 'read'], ['Edit', 'edit'], ['Write', 'edit'], ['Bash', 'execute'],
  ['Glob', 'search'], ['Grep', 'search'], ['WebSearch', 'fetch'], ['WebFetch', 'fetch'],
])
const bound = 16 * 1024
export const isActive = (turn) => ['in_progress', 'queued', 'waiting'].includes(turn?.status)
export const textOf = (parts) => (parts ?? []).map((part) => part.text ?? '').join('')

export function usageOf(usage) {
  const used = usage?.context_used
  const size = usage?.context_size
  if (Number.isSafeInteger(used) && used >= 0 && Number.isSafeInteger(size) && size > 0) {
    return { used, size }
  }
}

function planFrom(input) {
  if (!Array.isArray(input?.todos)) return
  return input.todos.slice(0, 100).filter((entry) => typeof entry?.content === 'string').map((entry) => ({
    content: entry.content.slice(0, 1024),
    status: entry.status,
    ...(typeof entry.activeForm === 'string' && { activeForm: entry.activeForm.slice(0, 1024) }),
  }))
}

// The official item log and the live raw tool rows use different field names.
// Keep only an individual call's bounded display data, scoped to its own turn.
function toolEntry(previous, { id, name, input, output, status }) {
  const tool = { ...previous, id, name: previous?.name || name || '工具调用' }
  tool.kind = toolKinds.get(tool.name) ?? 'other'
  tool.status = status === 'incomplete' ? 'cancelled' : status || previous?.status || 'in_progress'
  if (input != null) {
    const text = JSON.stringify(input)
    tool.inputTruncated = text.length > bound
    tool.rawInput = tool.inputTruncated ? { preview: text.slice(0, bound) } : input
    if (tool.name === 'TodoWrite') tool.todos = planFrom(input)
    const path = input.file_path ?? input.path
    if (typeof path === 'string') tool.locations = [{ path: path.slice(0, 1024) }]
  }
  if (output != null) {
    const text = typeof output === 'string' ? output : JSON.stringify(output)
    tool.output = text.slice(0, bound)
    tool.outputTruncated = text.length > bound
  }
  tool.isError = tool.status === 'failed'
  return tool
}

export function liveTool(tools, row) {
  const { title, input, body, output, status, toolCallId: id } = row.payload
  if (!id || !['tool_call', 'tool_update', 'tool_result'].includes(row.kind)) return
  const tool = toolEntry(tools.get(id), {
    id, name: title, input: input ?? body, output,
    status: status ?? (row.kind === 'tool_result' ? 'completed' : undefined),
  })
  tools.set(id, tool)
  const phase = ['completed', 'failed', 'cancelled'].includes(tool.status) ? 'end' : 'start'
  return { ...tool, type: 'tool', phase }
}

export function assistant(items, turn) {
  const text = []
  const thoughts = []
  const tools = new Map()
  let plan
  for (const item of items) {
    if (item.type === 'message' && item.role === 'assistant') text.push(textOf(item.content))
    if (item.type === 'reasoning') thoughts.push(textOf(item.summary))
    if (item.type === 'function_call' || item.type === 'function_call_output') {
      const id = item.call_id
      const tool = toolEntry(tools.get(id), {
        id, name: item.name, input: item.arguments, output: item.error ?? item.output, status: item.status,
      })
      tools.set(id, tool)
      if (tool.todos) plan = tool.todos
    }
  }
  if (turn?.status === 'failed') text.push('Mini 回合执行失败')
  if (turn?.status === 'cancelled') text.push('已停止')
  const usage = usageOf(turn?.usage)
  return {
    role: 'assistant',
    text: text.join('\n\n'),
    ...(thoughts.length && { thought: thoughts.join('\n\n') }),
    ...(tools.size && { tools: [...tools.values()] }),
    ...(plan && { plan }),
    ...(usage && { usage }),
    ...(turn?.status === 'failed' && { failed: true }),
  }
}

// The official data projection already folds raw chunks and excludes child
// sessions, replay rows and approval payloads. Never render both representations.
export async function loadHistory(client, sessionId, signal) {
  const session = await client.get(sessionId, signal)
  const groups = new Map()
  for await (const page of client.pages(sessionId, 'items', signal)) {
    for (const item of page.data) {
      if (!groups.has(item.turn_id)) groups.set(item.turn_id, [])
      groups.get(item.turn_id).push(item)
    }
  }
  const turns = new Map()
  for await (const page of client.pages(sessionId, 'turns', signal)) {
    for (const turn of page.data) turns.set(turn.id, turn)
  }
  const messages = []
  let turnId
  for (const [id, items] of groups) {
    const turn = turns.get(id)
    for (const item of items) {
      if (item.type === 'message' && item.role === 'user') {
        messages.push({ role: 'user', text: textOf(item.content) })
      }
    }
    if (isActive(turn)) {
      // resume will replay all output for just this turn, including pending forms.
      turnId = id
      continue
    }
    const reply = assistant(items, turn)
    if (reply.text || reply.tools || reply.thought) messages.push(reply)
  }
  const status = turnId && session.status !== 'requires_action' ? 'in_progress' : session.status
  return { sessionId, messages, status, ...(turnId && { turnId }),
    ...(session.agent?.model && { model: session.agent.model }) }
}

export async function toolsFor(client, sessionId) {
  const session = await client.get(sessionId)
  const tools = []
  for (const tool of session.agent?.tools ?? []) {
    if (tool.type === 'mcp' && tool.server_label) tools.push({ name: tool.server_label, kind: 'mcp' })
  }
  const names = new Set()
  for await (const page of client.pages(sessionId, 'items')) {
    for (const item of page.data) {
      if (item.type === 'function_call' && item.name) names.add(item.name)
    }
  }
  for (const name of names) tools.push({ name, kind: 'called' })
  return { tools }
}

// Locate the user's durable item rather than guessing from lastItemSeq, which
// already includes the submission and can also include later output.
export async function turnCursor(client, sessionId, turnId, signal) {
  const expected = turnId.replace(/^turn_/, 'itim_')
  for await (const page of client.pages(sessionId, 'items', signal, undefined, 'desc')) {
    if (!Array.isArray(page.items)) throw protocolError()
    const row = page.items.find((item) => item.itemId === expected &&
      item.source?.agentId === 'root' && item.payload?.role === 'user')
    if (row && Number.isSafeInteger(row.seq) && row.seq > 0) return row.seq - 1
  }
  throw protocolError()
}
