import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import test from 'node:test'
import { createTransport } from '../../bridge/managed/transport.mjs'
import { createActions } from '../../bridge/managed/actions.mjs'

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
        if (!body) return state.stream(endpoint.searchParams, options.signal)
        state.events.push({ key: options.headers['Idempotency-Key'], body })
        if (body.events[0].type === 'agent.session.input.cancel') return state.cancel(state.events.at(-1))
        return json({ inputId: state.token, accepted: true, mode: 'turn', disposition: 'inserted', lastItemSeq: 1 }, 202)
      }
      if (path === pathBase + '/items') return state.items(endpoint.searchParams, options.signal)
      if (path === pathBase + '/turns') return state.turns?.(endpoint.searchParams) ?? page([state.turn])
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
  const rows = [
    user(turn_id, 'go'),
    { turn_id, type: 'reasoning', summary: [{ text: 'check' }] },
    { turn_id, type: 'function_call', call_id: 'a', name: 'TodoWrite', arguments: { todos } },
    { turn_id, type: 'function_call_output', call_id: 'a', output: 'ok', status: 'completed' },
    { turn_id, type: 'message', role: 'assistant', content: [{ text: 'done' }] },
  ]
  state.items = (query) => {
    calls.push(query.get('after'))
    const ordered = query.get('order') === 'desc' ? rows.toReversed() : rows
    return query.has('after')
      ? page(ordered.slice(3), { logicalId: sessionId })
      : page(ordered.slice(0, 3), { logicalId: sessionId, nextCursor: 3, has_more: true })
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
  assert.deepEqual(pending.messages, [{ turnId: turn_id, role: 'user', text: 'go' }])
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
  const actions = createActions({
    sessionId, turnId, signal: new AbortController().signal, onEvent: (frame) => frames.push(frame),
    onCancel() {}, client: {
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
  assert.deepEqual(answers[2].event, { type: 'agent.session.input.cancel', turn_id: turnId })
  assert.equal(answers.length, 3)
})

test('a rejected Stop stays targeted and never falls back to session cancellation', async () => {
  const calls = []
  const turnId = 'turn_input_' + randomUUID()
  const actions = createActions({
    sessionId: 'owned', turnId, signal: new AbortController().signal,
    onEvent: () => assert.fail('Stop was not accepted'),
    onCancel: () => assert.fail('Stop was not accepted'),
    client: {
      async post(id, event, key) {
        calls.push({ id, event, key })
        throw Object.assign(new Error('stale turn'), { status: 409 })
      },
    },
  })
  await assert.rejects(actions.control('cancel', {}), { status: 409 })
  assert.equal(calls.length, 1)
  assert.deepEqual(calls[0].event, { type: 'agent.session.input.cancel', turn_id: turnId })
})

test('Stop replays its target and key after a lost receipt and probes despite unrelated SSE traffic', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const { api, state, send, sessionId } = await setup(t)
  const ready = Promise.withResolvers()
  let source, streamSignal
  state.stream = (_, signal) => {
    streamSignal = signal
    const body = new ReadableStream({
      start(controller) {
        source = controller
        signal.addEventListener('abort', () => controller.error(signal.reason), { once: true })
      },
    })
    return new Response(body, { headers: { ...contract, 'content-type': 'text/event-stream' } })
  }
  state.items = () => page([], { logicalId: sessionId })
  state.cancel = ({ key }) => {
    state.turn.status = 'cancelled'
    if (state.events.length === 2) throw new TypeError('lost response')
    return json({ inputId: key, accepted: true, mode: 'turn', disposition: 'existing' }, 202)
  }
  const pending = api.send({ ...send, text: 'stop me', onControl: ready.resolve })
  const control = await ready.promise
  await assert.rejects(control('cancel', {}), { status: 502 })
  await control('cancel', {})
  assert.deepEqual(state.events[1].body.events, [{ type: 'agent.session.input.cancel', turn_id: state.turnId }])
  assert.deepEqual(state.events[1], state.events[2])
  assert.notEqual(state.events[1].key, state.token)
  t.mock.timers.tick(300)
  source.enqueue(new TextEncoder().encode('event: other\ndata: {}\n\n'))
  await new Promise((resolve) => setImmediate(resolve))
  assert.equal(streamSignal.aborted, false)
  t.mock.timers.tick(100)
  assert.equal(streamSignal.aborted, true)
  assert.equal((await pending).stopReason, 'cancelled')
})

test('a mismatched item page cannot cross the verified session boundary', async (t) => {
  const { api, state, sessionId } = await setup(t)
  state.items = () => page([user(state.turnId, 'other workspace')], { logicalId: 'other' })
  await assert.rejects(api.load(sessionId), { status: 502 })
  await assert.rejects(api.tools(sessionId), { status: 502 })
})

test('a terminal SSE frame racing the control receipt does not abort an accepted cancellation', async () => {
  const { EventEmitter } = await import('node:events')
  const { createTurns } = await import('../../bridge/http/turn.mjs')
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
  res.emit('close')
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
  const { messages } = await api.export(sessionId)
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

// A sequence-ordered item log and a separate turn cursor, like Mini. Tool rows,
// steers and assistant messages all share their opener's turn id.
function timeline(state) {
  const items = []
  const turns = []
  const reads = []
  function read(resource, rows, query) {
    const limit = Number(query.get('limit'))
    const order = query.get('order')
    const after = query.get('after')
    reads.push([resource, order, limit, after])
    const ordered = order === 'desc' ? rows.toReversed() : rows
    const offset = after ? ordered.findIndex((row) => row.id === after || String(row.seq) === after) + 1 : 0
    if (after && !offset) throw new Error('missing cursor')
    const data = ordered.slice(offset, offset + limit)
    return page(data, {
      logicalId: state.session.id, has_more: offset + limit < rows.length,
      nextCursor: resource === 'items' ? data.at(-1)?.seq : data.at(-1)?.id,
    })
  }
  state.items = (query) => read('items', items, query)
  state.turns = (query) => read('turns', turns, query)
  function add(tools = 0, steer = false) {
    const n = turns.length
    const turn_id = 'turn_input_' + randomUUID()
    turns.push({ ...state.turn, id: turn_id })
    function push(row) {
      items.push({ id: 'itim_' + randomUUID(), turn_id, seq: items.length + 1, ...row })
    }
    push(user(turn_id, 'q' + n))
    if (steer) push({ type: 'message', role: 'user', content: [{ text: 'steer' + n }] })
    for (let j = 0; j < tools; j++) {
      const call_id = 'read' + j
      push({ type: 'function_call', name: 'Read', call_id, arguments: { file_path: 'doc-' + n } })
      push({ type: 'function_call_output', call_id, output: '回读 ' + n + '/' + j, status: 'completed' })
    }
    push({ type: 'message', role: 'assistant', content: [{ text: 'a' + n }] })
    state.session.lastItemSeq = items.length
  }
  return { reads, items, turns, add }
}

test('first paint reads the tail only, both page directions preserve whole turns without gaps or duplicates', async (t) => {
  const { api, state, sessionId } = await setup(t)
  const { add, reads } = timeline(state)
  for (let i = 0; i < 150; i++) add(i % 3, i % 5 === 0)
  let result = await api.load(sessionId)
  assert.deepEqual(reads, [['items', 'desc', 65, null], ['turns', 'desc', 64, null]])
  assert.equal(result.messages.at(-1).text, 'a149')
  assert.equal(result.newer, undefined)
  assert.ok(result.older)
  assert.equal(result.model, 'provider-model')
  await assert.rejects(api.load(sessionId, { cursor: result.older + 'x' }), { status: 400 })
  await assert.rejects(api.load(sessionId + 'x', { cursor: result.older }), { status: 400 })
  const backwards = [...result.messages]
  while (result.older) {
    result = await api.load(sessionId, { cursor: result.older })
    assert.ok(result.messages.length <= 64)
    assert.equal(result.messages[0].role, 'user')
    assert.equal(result.messages.at(-1).role, 'assistant')
    backwards.unshift(...result.messages)
  }
  const forwards = [...result.messages]
  while (result.newer) {
    result = await api.load(sessionId, { cursor: result.newer })
    forwards.push(...result.messages)
  }
  assert.equal(reads.filter(([resource]) => resource === 'turns').length, reads.length / 2)
  const exported = await api.export(sessionId)
  assert.equal(exported.messages.length, 330)
  assert.deepEqual(backwards, exported.messages)
  assert.deepEqual(forwards, exported.messages)
})

test('a single turn wider than one page retains all calls, including a split call/output pair', async (t) => {
  const { api, state, sessionId } = await setup(t)
  const { add, reads } = timeline(state)
  add()
  add(85, true)
  const latest = await api.load(sessionId)
  assert.equal(reads.filter(([resource]) => resource === 'items').length, 3)
  assert.deepEqual(latest.messages.map((row) => row.text), ['q1', 'steer1', 'a1'])
  const tools = latest.messages.at(-1).tools
  assert.equal(tools.length, 85)
  assert.ok(tools.every((tool, i) => tool.name === 'Read' && tool.output === '回读 1/' + i))
  const previous = await api.load(sessionId, { cursor: latest.older })
  assert.deepEqual(previous.messages.map((row) => row.text), ['q0', 'a0'])
  assert.deepEqual((await api.load(sessionId, { cursor: previous.newer })).messages, latest.messages)
})

test('message search returns one bounded window, reuses projected text and rechecks workspace and revision', async (t) => {
  const { api, state, sessionId } = await setup(t)
  const { reads, add } = timeline(state)
  for (let i = 0; i < 320; i++) add(2)
  const find = (query, index = 0) => api.search(sessionId, { query, index })
  const middle = await find(' READ ', 190)
  assert.equal(middle.total, 320)
  assert.equal(middle.index, 190)
  assert.equal(middle.messages.length, 64)
  assert.equal(middle.messages[middle.focus].text, 'a190')
  assert.ok(middle.older && middle.newer)
  assert.equal(reads.filter(([resource]) => resource === 'items').length, 4)
  const cold = reads.length
  const first = await find('回读 0/1')
  assert.equal(first.total, 1)
  assert.equal(first.messages[first.focus].text, 'a0')
  assert.equal(first.older, undefined)
  const last = await find('read', 639)
  assert.equal(last.index, 319)
  assert.equal(last.messages[last.focus].text, 'a319')
  assert.equal(last.newer, undefined)
  assert.deepEqual(await api.contains(sessionId, { query: 'doc-318' }), { sessionId, matched: true })
  assert.deepEqual(await api.contains(sessionId, { query: 'none' }), { sessionId, matched: false })
  const missing = await find('missing')
  assert.deepEqual([missing.messages, missing.focus, missing.total, missing.index], [[], -1, 0, 0])
  assert.equal(reads.length, cold)
  const previous = await api.load(sessionId, { cursor: middle.older })
  const next = await api.load(sessionId, { cursor: middle.newer })
  assert.equal(previous.messages.at(-1).text, 'a' + (Number(middle.messages[0].text.slice(1)) - 1))
  assert.equal(next.messages[0].text, 'q' + (Number(middle.messages.at(-1).text.slice(1)) + 1))
  add(1)
  assert.equal((await find('read')).total, 321)
  state.session.metadata.nsh_workspace = 'moved'
  await assert.rejects(find('read'), { code: 'PERI_SCOPE' })
  await assert.rejects(api.contains(sessionId, { query: 'a' }), { code: 'PERI_SCOPE' })
  await assert.rejects(api.export(sessionId), { code: 'PERI_SCOPE' })
})

test('history handles empty sessions and does not cache a waiting turn as terminal', async (t) => {
  const { api, state, sessionId } = await setup(t)
  const { turns, add, reads } = timeline(state)
  assert.deepEqual((await api.load(sessionId)).messages, [])
  assert.deepEqual(reads, [['items', 'desc', 65, null]])
  add()
  turns[0].status = 'waiting'
  state.session.status = 'requires_action'
  const pending = await api.search(sessionId, { query: 'q0', index: 0 })
  assert.equal(pending.turnId, turns[0].id)
  assert.equal(pending.status, 'requires_action')
  assert.deepEqual(pending.messages, [{ turnId: turns[0].id, text: 'q0', role: 'user' }])
  state.session.status = 'idle'
  turns[0].status = 'failed'
  const failed = await api.search(sessionId, { query: '失败', index: 0 })
  assert.equal(failed.total, 1)
  assert.equal(failed.messages[failed.focus].failed, true)
})

test('non-progressing upstream pages fail closed, and aborted search never populates the cache', async (t) => {
  const { api, state, sessionId } = await setup(t)
  let calls = 0
  state.items = () => {
    calls++
    return page([user(state.turnId, 'go')], { logicalId: sessionId, has_more: true, nextCursor: 1 })
  }
  await assert.rejects(api.load(sessionId), { status: 502 })
  assert.equal(calls, 2)
  const control = new AbortController()
  state.items = (query, signal) => {
    control.abort()
    assert.ok(signal.aborted)
    return page([user(state.turnId, 'stale')], { logicalId: sessionId })
  }
  const query = { query: 'new', index: 0 }
  await assert.rejects(api.search(sessionId, query, control.signal), { name: 'AbortError' })
  state.items = () => page([user(state.turnId, 'new')], { logicalId: sessionId })
  assert.equal((await api.search(sessionId, query)).total, 1)
})

test('a timestamp tie only fetches the specific missing turn, preserving its terminal status', async (t) => {
  const { api, state, sessionId } = await setup(t)
  const { add, turns, items } = timeline(state)
  add()
  add()
  turns[1].id = state.turnId
  state.turn.status = 'cancelled'
  for (const item of items.slice(2)) item.turn_id = state.turnId
  state.turns = () => page([turns[0]], { has_more: true, nextCursor: turns[0].id })
  const result = await api.load(sessionId)
  assert.deepEqual(result.messages.map((row) => row.text), ['q0', 'a0', 'q1', 'a1\n\n已停止'])
  assert.equal(state.calls.filter((path) => path.endsWith('/turns')).length, 1)
  assert.equal(state.calls.filter((path) => path.endsWith('/turns/' + state.turnId)).length, 1)
})

test('a fifth indexed session evicts the least recently used session', async (t) => {
  const { api, state } = await setup(t)
  const snapshots = []
  for (let i = 0; i < 5; i++) {
    const { sessionId } = await api.prepare(undefined, 'session' + i)
    state.turn.session_id = sessionId
    const { add, reads } = timeline(state)
    add()
    snapshots.push({ session: state.session, items: state.items, turns: state.turns, reads })
  }
  async function search(i) {
    Object.assign(state, snapshots[i])
    assert.equal((await api.contains(state.session.id, { query: 'q0' })).matched, true)
    return state.reads.length
  }
  for (const n of [0, 1, 2, 3, 0, 4, 0]) assert.equal(await search(n), 2)
  assert.equal(await search(1), 4)
})

test('search beyond the cache budget streams through later hits and retains no partial index', async (t) => {
  const { api, state, sessionId } = await setup(t)
  const { add, reads, items } = timeline(state)
  for (let n = 0; n < 520; n++) add()
  const text = 'x'.repeat(256 * 1024)
  for (let n = 0; n < 17; n++) items[n * 2].content[0].text = text
  const first = await api.search(sessionId, { query: 'a', index: 265 })
  assert.equal(first.total, 520)
  assert.equal(first.messages[first.focus].text, 'a265')
  assert.equal(first.messages.length, 64)
  assert.ok(first.older && first.newer)
  const count = reads.length
  const last = await api.search(sessionId, { query: 'a', index: 519 })
  assert.ok(reads.length > count)
  assert.equal(last.total, 520)
  assert.equal(last.messages[last.focus].text, 'a519')
  assert.equal(last.newer, undefined)
})

test('search finds full official tool I/O but only returns an excerpt beyond the preview', async (t) => {
  const { api, state, sessionId } = await setup(t)
  const { add, items } = timeline(state)
  add(2)
  const cutoff = 16 * 1024
  const padding = 'x'.repeat(cutoff)
  items[1].arguments = { command: 'İ'.repeat(cutoff) + '🚀'.repeat(41) + 'ArgNeedle' + padding + 'input-private-tail' }
  items[2].output = padding.slice(0, -2) + '输出边界' + padding + 'ResultNeedle' + padding + 'output-private-tail'
  items[4].error = { message: padding + 'ErrorNeedle' }
  items[4].output = 'unused-output'
  const read = state.items
  state.items = async (query) => {
    const data = await read(query).json()
    return json({ ...data, items: [{ payload: { text: 'raw-private-field' } }] })
  }

  const find = (query) => api.search(sessionId, { query, index: 0 })
  for (const word of ['ArgNeedle', '输出边界', 'ResultNeedle', 'ErrorNeedle']) {
    const result = await find(word.toLowerCase())
    assert.equal(result.total, 1)
    assert.equal(result.focus, 1)
    assert.ok(result.excerpt.includes(word))
    assert.ok(result.excerpt.length <= 180)
    assert.ok(result.excerpt.isWellFormed())
    assert.equal((await api.contains(sessionId, { query: word })).matched, true)
    assert.ok(!JSON.stringify(result.messages).includes(word))
    assert.ok(!JSON.stringify(result).includes('private-tail'))
  }
  assert.equal((await find('Read')).excerpt, undefined)
  assert.equal((await find('unused-output')).total, 0)
  assert.equal((await api.contains(sessionId, { query: 'raw-private-field' })).matched, false)
  for (const view of [await api.load(sessionId), await api.export(sessionId)]) {
    const { tools } = view.messages[1]
    assert.equal(tools[0].inputTruncated, true)
    assert.equal(tools[0].outputTruncated, true)
    assert.equal(tools[0].rawInput.preview.length, cutoff)
    assert.equal(tools[0].output.length, cutoff)
    assert.doesNotMatch(JSON.stringify(view), /Needle|private-tail|raw-private-field|details|terms/)
  }
})
