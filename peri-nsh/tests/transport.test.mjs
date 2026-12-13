import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import test from 'node:test'
import { createTransport } from '../bridge/transport.mjs'
import { createActions } from '../bridge/actions.mjs'

const baseUrl = 'http://127.0.0.1:8008'
const sessions = '/v1/agents/sessions'
const apiKey = randomUUID()
const contract = { 'x-peri-swarm-contract': '1' }
const json = (value, status = 200) => Response.json(value, { status, headers: contract })
const page = (data, fields) => json({ data, has_more: false, ...fields })
const user = (turn_id, text) => ({
  id: turn_id.replace('turn_', 'itim_'), turn_id, type: 'message', role: 'user',
  content: [{ type: 'input_text', text }],
})
const usage = { context_used: 321, context_size: 1024 }
const source = { agentId: 'root', taskId: null }

function stream(frames) {
  const raw = ': connected\r\n\r\n' + frames.map(({ event, data, id }) =>
    (id ? 'id: ' + id + '\r\n' : '') + 'event: ' + event + '\r\ndata: ' + JSON.stringify(data) + '\r\n\r\n',
  ).join('')
  const bytes = new TextEncoder().encode(raw)
  return new Response(new ReadableStream({
    start(controller) {
      for (let offset = 0; offset < bytes.length; offset += 5) controller.enqueue(bytes.slice(offset, offset + 5))
      controller.close()
    },
  }), { headers: { ...contract, 'content-type': 'text/event-stream' } })
}

// A strict fetch fixture speaks only the public Managed Agents routes.
async function setup(t) {
  const state = { calls: [], events: [], token: randomUUID() }
  state.turnId = 'turn_input_' + state.token
  const api = createTransport({
    baseUrl, apiKey, cwd: '/nsh-workspace',
    async fetch(url, options) {
      const endpoint = new URL(url)
      assert.equal(endpoint.origin, baseUrl)
      assert.equal(options.headers.Authorization, 'Bearer ' + apiKey)
      assert.equal(options.headers['OpenAI-Beta'], 'agents=v1')
      assert.equal(options.headers['x-peri-swarm-expect'], '1')
      assert.equal(options.redirect, 'error')
      const path = endpoint.pathname
      const body = options.body && JSON.parse(options.body)
      state.calls.push(options.method + ' ' + path)
      if (path === sessions && body) {
        state.create = body
        state.session = {
          id: body.logicalId, logicalId: body.logicalId, object: 'agent.session', metadata: body.metadata,
          agent: body.agent, environment: body.environment, status: 'idle', lastItemSeq: 0,
          required_actions: [], last_active_at: 1700000000,
        }
        return json(state.session, 201)
      }
      const pathBase = sessions + '/' + state.session.id
      if (path === pathBase) return state.get?.() ?? json(state.session)
      if (path === sessions) {
        state.filter = endpoint.searchParams
        return page([state.session], { has_more: true })
      }
      if (path === pathBase + '/events') {
        if (!body) return state.stream(endpoint.searchParams)
        state.events.push({ key: options.headers['Idempotency-Key'], body })
        return json({ inputId: state.token, accepted: true, mode: 'turn', disposition: 'inserted', lastItemSeq: 1 }, 202)
      }
      if (path === pathBase + '/items') return state.items(endpoint.searchParams)
      if (path === pathBase + '/turns') return page([state.turn])
      if (path === pathBase + '/turns/' + state.turnId) return json(state.turn)
      throw new Error('unexpected managed route')
    },
  })
  t.after(() => api.close())
  const { sessionId, model } = await api.prepare(undefined, 'First conversation', 'provider-model')
  assert.equal(model, 'provider-model')
  state.turn = { id: state.turnId, session_id: sessionId, status: 'completed', usage }
  state.frames = []
  const send = {
    sessionId, turnId: state.token, signal: new AbortController().signal,
    onEvent: (frame) => state.frames.push(frame),
    onControl: (control) => { state.control = control },
  }
  return { api, state, sessionId, send }
}

test('create and list preserve server metadata, model, paging and workspace scope', async (t) => {
  const { api, state, sessionId } = await setup(t)
  const { metadata, environment } = state.create
  assert.equal(metadata.nsh_title, 'First conversation')
  assert.equal(metadata.nsh_workspace.length, 64)
  assert.equal(JSON.stringify(state.create).includes('/nsh-workspace'), false)
  assert.deepEqual(environment, { type: 'none' })
  assert.equal((await api.prepare(sessionId)).sessionId, sessionId)
  const result = await api.list()
  assert.equal(state.filter.get('metadata[nsh_workspace]'), metadata.nsh_workspace)
  assert.deepEqual(result, {
    sessions: [{ sessionId, title: 'First conversation', updatedAt: '2023-11-14T22:13:20.000Z' }],
    nextCursor: sessionId,
  })
  await assert.rejects(api.prepare(sessionId, 'replace'))
  const calls = state.calls.length
  for (const bad of ['foreign', '../agents', 'x?admin=true', sessionId + '/events']) {
    await assert.rejects(api.load(bad), { code: 'PERI_SCOPE' })
    await assert.rejects(api.list({ cursor: bad }), { code: 'PERI_SCOPE' })
  }
  assert.equal(state.calls.length, calls)
  state.session.metadata.nsh_workspace = 'moved'
  await assert.rejects(api.tools(sessionId), { code: 'PERI_SCOPE' })
  await assert.rejects(api.list(), { code: 'PERI_SCOPE' })
})

test('unexpected routes, leaked credentials, raw gateway errors and redirects fail closed', async (t) => {
  const { api, state, sessionId } = await setup(t)
  for (const url of ['https://upstream.test', 'http://127.0.0.1:8080/?x', 'http://user@127.0.0.1:8080']) {
    assert.throws(() => createTransport({ baseUrl: url, apiKey, cwd: '/' }))
  }
  state.get = () => json({ error: { code: 'other_error', message: apiKey } }, 503)
  await assert.rejects(api.prepare(sessionId), (error) => !error.message.includes(apiKey))
  state.get = () => json({ error: { code: 'unknown_agent' } }, 404)
  await assert.rejects(api.prepare(sessionId), { code: 'PERI_SCOPE' })
  state.get = () => Response.json(state.session)
  await assert.rejects(api.prepare(sessionId), { status: 502 })
})

test('history follows item cursors and links tool output, plan, reasoning and context to the right turn', async (t) => {
  const { api, state, sessionId } = await setup(t)
  const turn_id = state.turnId
  const todos = [{ content: 'check release', status: 'pending' }]
  const calls = []
  state.items = (query) => {
    calls.push(query.get('after'))
    return query.has('after')
      ? page([
        { turn_id, type: 'function_call_output', call_id: 'a', output: 'ok', status: 'completed' },
        { turn_id, type: 'message', role: 'assistant', content: [{ text: 'done' }] },
      ], { logicalId: sessionId })
      : page([
        user(turn_id, 'go'),
        { turn_id, type: 'reasoning', summary: [{ text: 'check' }] },
        { turn_id, type: 'function_call', call_id: 'a', name: 'TodoWrite', arguments: { todos } },
      ], { logicalId: sessionId, nextCursor: 3, has_more: true })
  }
  state.session.agent.tools = [{ type: 'mcp', server_label: 'docs', transport: { server_url: apiKey } }]
  const { messages } = await api.load(sessionId)
  assert.deepEqual(calls, [null, '3'])
  assert.equal(messages.length, 2)
  assert.equal(messages[1].thought, 'check')
  assert.deepEqual(messages[1].plan, todos)
  assert.deepEqual(messages[1].usage, { used: 321, size: 1024 })
  assert.equal(messages[1].tools[0].output, 'ok')
  assert.equal(messages[1].text, 'done')
  assert.deepEqual(await api.tools(sessionId), { tools: [
    { kind: 'mcp', name: 'docs' }, { kind: 'called', name: 'TodoWrite' },
  ] })
  state.turn.status = 'waiting'
  state.session.status = 'requires_action'
  const pending = await api.load(sessionId)
  assert.equal(pending.turnId, turn_id)
  assert.deepEqual(pending.messages, [{ role: 'user', text: 'go' }])
})

function item(kind, itemId, payload, seq, origin = source) {
  return { event: 'item', id: seq, data: { itemId, source: origin, seq, kind, payload } }
}

function event(turn, name, fields) {
  const type = 'agent.session.turn.' + name
  return { event: type, data: { type, session_id: turn.session_id, turn_id: turn.id, ...fields } }
}

test('subscribe before input, decode split UTF-8, isolate turns, fold completions and stream tools', async (t) => {
  const { api, state, send, sessionId } = await setup(t)
  const { turn, token } = state
  const stale = { ...turn, id: 'other' }
  const todos = [{ content: 'review', status: 'in_progress' }]
  state.stream = () => stream([
    event(stale, 'completed', { turn: stale }),
    event(stale, 'output_text.delta', { item_id: 'x', delta: 'ignored' }),
    event({ ...turn, session_id: 'other' }, 'output_text.delta', { item_id: 'x', delta: 'ignored' }),
    item('message', 'itim_input_' + token, { role: 'user' }, 1),
    item('thought', 'hidden', { text: 'child', delta: true }, undefined, { agentId: 'child' }),
    item('thought', 'r', { text: '想', delta: true }),
    item('thought', 'r', { text: '想法', complete: true }, 2),
    item('tool_call', 'call', { toolCallId: 't', title: 'TodoWrite', input: { todos } }, 3),
    item('tool_result', 'output', { toolCallId: 't', output: 'ok', status: 'completed' }, 4),
    event(turn, 'output_text.delta', { item_id: 'm', delta: '一' }),
    item('message', 'm', { text: '一二', role: 'assistant', complete: true }, 5),
    event(turn, 'output_text.done', { item_id: 'm', text: '一二' }),
    event(turn, 'completed', { turn }),
  ])
  const done = await api.send({ ...send, text: 'hello' })
  assert.deepEqual(done, { sessionId, stopReason: 'end_turn', text: '一二' })
  assert.deepEqual(state.calls.slice(-2), [
    'GET ' + sessions + '/' + sessionId + '/events',
    'POST ' + sessions + '/' + sessionId + '/events',
  ])
  assert.deepEqual(state.events, [{
    key: token, body: { events: [{
      type: 'agent.session.input.message',
      input: [{ type: 'message', role: 'user', content: [{ type: 'input_text', text: 'hello' }] }],
    }] },
  }])
  const frames = (type) => state.frames.filter((frame) => frame.type === type)
  assert.equal(frames('delta').map((e) => e.text).join(''), '一二')
  assert.equal(frames('thought').map((e) => e.text).join(''), '想法')
  assert.deepEqual(frames('plan')[0].entries, todos)
  assert.deepEqual(frames('usage'), [{ type: 'usage', used: 321, size: 1024 }])
  assert.deepEqual(frames('tool').map((e) => [e.id, e.phase]), [['t', 'start'], ['t', 'end']])
})

test('gap refreshes from the last durable item, not the heartbeat or delta', async (t) => {
  const { api, state, send } = await setup(t)
  const { turn, token } = state
  state.turn = { ...turn, status: 'in_progress' }
  const cursors = []
  state.stream = (params) => {
    cursors.push(params.get('afterSeq'))
    return cursors.length === 1 ? stream([
      item('message', 'itim_input_' + token, { role: 'user' }, 1),
      event(turn, 'output_text.delta', { delta: 'he', item_id: 'a' }),
      { event: 'heartbeat', data: { lastItemSeq: 400 } },
      { event: 'gap', data: { fromSeq: 2, toSeq: 400 } },
    ]) : stream([
      event(turn, 'output_text.delta', { delta: 'hello', item_id: 'a', event_id: 'evt_item_2_text_delta' }),
      event(turn, 'completed', { turn }),
    ])
  }
  assert.equal((await api.send({ ...send, text: 'hi' })).text, 'hello')
  assert.deepEqual(cursors, [null, '1'])
  assert.equal(state.frames.filter((e) => e.type === 'delta').map((e) => e.text).join(''), 'hello')
  assert.equal(state.events.length, 1)
})

test('resuming a turn that finished during reconnect never sends another input or returns a later turn', async (t) => {
  const { api, state, send, sessionId } = await setup(t)
  const turn_id = state.turnId
  state.items = () => page([
    user(turn_id, 'hello'),
    { turn_id, type: 'message', role: 'assistant', content: [{ text: 'previous' }] },
    { turn_id: 'other', type: 'message', role: 'assistant', content: [{ text: 'later' }] },
  ], {
    logicalId: sessionId, items: [item('message', 'itim_input_' + state.token, { role: 'user' }, 8).data],
  })
  const done = await api.resume({ ...send, turnId: turn_id })
  assert.equal(done.text, 'previous')
  assert.equal(state.events.length, 0)
})

test('active turn controls enforce request kind, one answer, full form shape and targeted cancellation', async () => {
  const turnId = 'turn_input_' + randomUUID()
  const answers = []
  const frames = []
  const sessionId = 'owned'
  let status = 'waiting'
  const actions = createActions({
    sessionId, turnId, signal: new AbortController().signal, onEvent: (frame) => frames.push(frame),
    onCancel() {}, client: {
      turn: async () => ({ status }),
      async post(id, event, key) {
        answers.push({ id, event })
        return { requestId: event.request_id, accepted: true, inputId: key }
      },
    },
  })
  const choice = { const: 'v', title: 'Value' }
  const form = {
    type: 'peri_elicitation_request', turn_id: turnId, request_id: 'elicit_x',
    request: {
      type: 'form', message: 'questions',
      requestedSchema: { properties: {
        ask_user_question_0: { type: 'string', title: 'first', oneOf: [choice] },
        ask_user_question_1: { type: 'array', title: 'second', items: { anyOf: [choice] } },
      } },
    },
  }
  const approval = {
    type: 'mcp_approval_request', turn_id: turnId, request_id: 'appr_x',
    request: { type: 'mcp_tool_call', message: 'permission', arguments: { filename: 'test' } },
  }
  const snapshot = { id: sessionId, required_actions: [form, approval] }
  actions.update({ ...snapshot, id: 'other' })
  actions.update({ id: sessionId, required_actions: [{ ...approval, turn_id: 'other' }] })
  assert.equal(frames.length, 0)
  actions.update(snapshot)
  const question = frames.at(-1)
  assert.equal(question.type, 'question')
  assert.equal(question.questions[1].multiple, true)
  const answer = { requestId: form.request_id, action: 'accept', content: { ask_user_question_0: 'custom' } }
  await assert.rejects(actions.control('answer', answer), { status: 400 })
  await assert.rejects(actions.control('permission', answer), { status: 409 })
  answer.content.ask_user_question_1 = ['v', 'custom']
  const first = actions.control('answer', answer)
  await assert.rejects(actions.control('answer', answer), { status: 409 })
  await first
  assert.equal(answers.length, 1)
  assert.deepEqual(answers[0].event, {
    type: 'agent.session.input.peri_elicitation_request_result', request_id: form.request_id,
    response: { action: 'accept', content: answer.content },
  })
  assert.equal(frames.at(-1).type, 'permission')
  await actions.control('permission', { requestId: approval.request_id, optionId: 'deny' })
  assert.deepEqual(answers[1].event.response, { type: 'mcp_tool_call', decision: 'deny' })
  await actions.control('cancel', {})
  assert.deepEqual(answers[2].event, { type: 'agent.session.input.cancel' })
  status = 'completed'
  await assert.rejects(actions.control('cancel', {}), { status: 409 })
  assert.equal(answers.length, 3)
})

test('a mismatched item page cannot cross the verified session boundary', async (t) => {
  const { api, state, sessionId } = await setup(t)
  state.items = () => page([user(state.turnId, 'other workspace')], { logicalId: 'other' })
  await assert.rejects(api.load(sessionId), { status: 502 })
  await assert.rejects(api.tools(sessionId), { status: 502 })
})

test('a terminal SSE frame racing the control receipt does not abort an accepted cancellation', async () => {
  const { EventEmitter } = await import('node:events')
  const { createTurns } = await import('../bridge/http-turn.mjs')
  const res = Object.assign(new EventEmitter(), {
    writeHead() {}, flushHeaders() {},
    end(data) { this.result = JSON.parse(data) },
  })
  const terminal = Promise.withResolvers()
  const acknowledged = Promise.withResolvers()
  const turns = createTurns({
    async send({ signal, onControl }) {
      onControl(async () => {
        terminal.resolve()
        await acknowledged.promise
        signal.throwIfAborted()
      })
      await terminal.promise
      return { sessionId: 'session', text: '', stopReason: 'cancelled' }
    },
  })
  const sending = turns.send({ turnId: 'run' }, res)
  const cancelled = turns.control('cancel', { turnId: 'run' })
  await sending
  assert.equal(res.result.stopReason, 'cancelled')
  acknowledged.resolve()
  assert.deepEqual(await cancelled, { ok: true })
  await assert.rejects(turns.control('cancel', { turnId: 'run' }), { status: 409 })
})

test('history stays on the same cursor if multi-frame items exceed the raw page budget', async (t) => {
  const { api, state, sessionId } = await setup(t)
  const requests = []
  state.items = (query) => {
    const limit = query.get('limit')
    const cursor = query.get('after')
    requests.push([query.get('order'), limit, cursor])
    if (!cursor) {
      return page([user(state.turnId, 'before')], { logicalId: sessionId, nextCursor: 500, has_more: true })
    }
    if (limit === '500') return json({ error: { code: 'items_scan_limit' } }, 422)
    return page([{ turn_id: state.turnId, role: 'assistant', type: 'message', content: [{ text: 'after' }] }],
      { logicalId: sessionId })
  }
  const { messages } = await api.load(sessionId)
  assert.deepEqual(messages.map(m => m.text), ['before', 'after'])
  assert.deepEqual(requests, [['asc', '500', null], ['asc', '500', '500'], ['asc', '100', '500']])
})

test('a persistent scan limit fails after the single bounded retry', async (t) => {
  const { api, state, sessionId } = await setup(t)
  let count = 0
  state.items = () => {
    count++
    return json({ error: { code: 'items_scan_limit' } }, 422)
  }
  await assert.rejects(api.load(sessionId), { code: 'ITEMS_SCAN_LIMIT' })
  assert.equal(count, 2)
})

test('resume locates the durable user input from the newest page then reads the turn forwards', async (t) => {
  const { api, state, send, sessionId } = await setup(t)
  const calls = []
  state.items = (query) => {
    calls.push([query.get('order'), query.get('after')])
    if (query.get('order') === 'desc') {
      return page([user(state.turnId, 'go')], {
        logicalId: sessionId, has_more: true, nextCursor: 11501,
        items: [item('message', 'itim_input_' + state.token, { role: 'user' }, 11999).data],
      })
    }
    return page([{ type: 'message', role: 'assistant', turn_id: state.turnId, content: [{ text: 'ok' }] }],
      { logicalId: sessionId })
  }
  const response = await api.resume({ ...send, turnId: state.turnId })
  assert.equal(response.text, 'ok')
  assert.deepEqual(calls, [['desc', null], ['asc', '11998']])
})
