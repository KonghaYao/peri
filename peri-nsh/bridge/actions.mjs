import { randomUUID } from 'node:crypto'
import { HttpError } from './http-input.mjs'
import { isActive } from './projection.mjs'
import { protocolError } from './agents.mjs'

const stale = () => new HttpError(409, '请求已结束或正在处理，请刷新会话')
const invalid = () => new HttpError(400, '请完整回答当前问题')
const text = (value) => typeof value === 'string' && value.trim().length > 0

function prompt(action) {
  const { request_id: requestId, request } = action
  if (action.type === 'mcp_approval_request' && request?.type === 'mcp_tool_call') {
    return {
      type: 'permission', requestId, title: request.message, input: request.arguments,
      options: [
        { id: 'approve', name: '允许本次', kind: 'allow_once' },
        { id: 'deny', name: '拒绝本次', kind: 'reject_once' },
      ],
    }
  }
  if (action.type !== 'peri_elicitation_request' || request?.type !== 'form') throw protocolError()
  const fields = Object.entries(request.requestedSchema?.properties ?? {}).sort()
  if (!fields.length || fields.length > 4) throw protocolError()
  const questions = fields.map(([id, field], index) => {
    if (id !== 'ask_user_question_' + index || !['array', 'string'].includes(field.type)) throw protocolError()
    const multiple = field.type === 'array'
    const choices = multiple ? field.items?.anyOf : field.oneOf
    const options = (choices ?? []).map((choice) => ({
      value: choice.const, label: choice.title, description: choice.description,
    }))
    return { id, title: field.title, description: field.description, multiple, options }
  })
  return { type: 'question', requestId, title: request.message, questions }
}

function responseFor(pending, method, body) {
  const request_id = pending.requestId
  if (pending.type === 'permission' && method === 'permission') {
    const decision = body.optionId
    if (!['approve', 'deny'].includes(decision)) throw invalid()
    return {
      type: 'agent.session.input.mcp_approval_request_result', request_id,
      response: { type: 'mcp_tool_call', decision },
    }
  }
  if (pending.type !== 'question' || method !== 'answer') throw stale()
  const { action, content } = body
  if (action === 'accept') {
    if (!content || Object.keys(content).length !== pending.questions.length) throw invalid()
    for (const field of pending.questions) {
      const value = content[field.id]
      if (field.multiple ? !Array.isArray(value) || !value.length || !value.every(text) : !text(value)) {
        throw invalid()
      }
    }
  } else if (!['decline', 'cancel'].includes(action) || content !== undefined) {
    throw invalid()
  }
  return {
    type: 'agent.session.input.peri_elicitation_request_result', request_id,
    response: { action, ...(action === 'accept' && { content }) },
  }
}

// Keep the stream reading while a decision is pending. Settlement, withdrawal,
// expiry and a second simultaneous request are all snapshots from the gateway.
export function createActions({ client, sessionId, turnId, onEvent, signal, onCancel }) {
  const settled = new Set()
  let queue = []
  let current
  let delivering = false
  const cancelKey = randomUUID()

  function advance() {
    const next = queue.find((action) => !settled.has(action.request_id))
    if (current && next?.request_id !== current.requestId) {
      onEvent({ type: 'status', text: '正在等待 Mini…', requestId: current.requestId })
      current = undefined
    }
    if (next && !current) {
      current = prompt(next)
      onEvent(current)
    }
  }

  function update(session) {
    if (session.id !== sessionId) return
    queue = (session.required_actions ?? []).filter((action) => action.turn_id === turnId)
    advance()
  }

  async function control(method, body) {
    if (delivering || signal.aborted) throw stale()
    delivering = true
    try {
      if (method === 'cancel') {
        // The public cancel event has no target field. Never send one on
        // behalf of a stale browser whose turn has already ended.
        const turn = await client.turn(sessionId, turnId, signal)
        if (!isActive(turn)) throw stale()
        const receipt = await client.post(sessionId, { type: 'agent.session.input.cancel' }, cancelKey, signal)
        if (!receipt?.accepted || receipt.inputId !== cancelKey) throw protocolError()
        onEvent({ type: 'status', text: '已请求停止，正在等待回合结束…' })
        onCancel()
        return
      }
      if (!current || current.requestId !== body.requestId) throw stale()
      const event = responseFor(current, method, body)
      const receipt = await client.post(sessionId, event, body.requestId, signal)
      if (receipt?.requestId !== body.requestId) throw protocolError()
      settled.add(body.requestId)
      advance()
    } finally {
      delivering = false
    }
  }

  return { update, control }
}
