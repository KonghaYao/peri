import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import test from 'node:test'
import { observeTurn } from '../../bridge/managed/events.mjs'
import { createHistory } from '../../bridge/managed/history.mjs'
import { validate } from '../../bridge/http/input.mjs'
import { turnCursor } from '../../bridge/managed/projection.mjs'
import { createTransport } from '../../bridge/managed/transport.mjs'

const token = randomUUID()
const turnId = 'turn_input_' + token
const opener = {
  itemId: 'itim_input_' + token, seq: 105, kind: 'message', source: { agentId: 'root' },
  truncated: true, payload: { _truncated: true, originalBytes: 1048610 },
}
const user = { id: opener.itemId, type: 'message', role: 'user', turn_id: turnId, content: [{ text: 'question' }] }
const reply = { id: 'itim_answer', type: 'message', role: 'assistant', turn_id: turnId, content: [{ text: 'final' }] }

for (const status of ['in_progress', 'requires_action']) {
  test('a turn finishing after the ' + status + ' item read refreshes the tail, including its reply', async () => {
    let gets = 0
    let reads = 0
    const history = createHistory({
      async get(id) { return { id, status: ++gets === 1 ? status : 'idle' } },
      async *pages(id, resource, signal, after, order, limit) {
        assert.equal(order, 'desc')
        assert.equal(after, undefined)
        assert.ok(limit <= 65)
        const data = resource === 'items'
          ? ++reads === 1 ? [user] : [reply, user]
          : [{ id: turnId, status: 'completed' }]
        yield { data, has_more: false }
      },
    })
    const result = await history.load('session')
    assert.equal(result.status, 'idle')
    assert.equal(result.turnId, undefined)
    assert.deepEqual(result.messages.map((row) => row.text), ['question', 'final'])
    assert.equal(reads, 2)
    assert.equal(gets, 2)
  })
}

test('a lagging session snapshot never marks a terminal or empty result as resumable', async () => {
  let reads = 0
  const history = createHistory({
    async get(id) { return { id, status: 'in_progress' } },
    async *pages(id, resource, signal, after, order) {
      if (resource === 'items') reads++
      const data = resource === 'items'
        ? order === 'desc' ? [reply, user] : [user, reply]
        : [{ id: turnId, status: 'completed' }]
      yield { data, has_more: false }
    },
  })
  const tail = await history.load('session')
  assert.equal(tail.status, 'idle')
  assert.equal(tail.messages.at(-1).text, 'final')
  assert.ok(reads <= 2)
  const none = await history.search('session', { query: 'missing', index: 0 })
  assert.equal(none.status, 'idle')
  assert.equal(none.turnId, undefined)
})

test('a live turn remains resumable when its truncated opener is absent from the official projection', async () => {
  const history = createHistory({
    async get(id) { return { id, status: 'in_progress' } },
    async *pages(id, resource) {
      const data = resource === 'items' ? [] : [{ id: turnId, status: 'in_progress' }]
      yield { data, items: [opener], has_more: false }
    },
  })
  const result = await history.load('session')
  assert.equal(result.status, 'in_progress')
  assert.equal(result.turnId, turnId)
  assert.deepEqual(result.messages, [])
})

for (const method of ['resume', 'send']) {
  test(method + ' uses the exact truncated input sequence to recover the accepted turn', async (t) => {
    const contract = { 'x-peri-swarm-contract': '1' }
    const json = (value, status = 200) => Response.json(value, { status, headers: contract })
    const calls = []
    let session
    let posts = 0
    const api = createTransport({
      cwd: '/test', apiKey: randomUUID(), baseUrl: 'http://127.0.0.1:1234',
      async fetch(url, options) {
        const { pathname, searchParams } = new URL(url)
        if (pathname.endsWith('/sessions')) {
          const body = JSON.parse(options.body)
          session = { ...body, id: body.logicalId, lastItemSeq: 500, status: 'idle' }
          return json(session, 201)
        }
        if (pathname.endsWith('/' + session.id)) return json(session)
        if (pathname.endsWith('/turns/' + turnId)) return json({ session_id: session.id, id: turnId, status: 'completed' })
        if (pathname.endsWith('/events')) {
          if (options.method === 'POST') {
            posts++
            assert.equal(options.headers['Idempotency-Key'], token)
            return json({ inputId: token, accepted: true, mode: 'turn', disposition: 'existing' }, 202)
          }
          return new Response('', { headers: { ...contract, 'content-type': 'text/event-stream' } })
        }
        assert.ok(pathname.endsWith('/items'))
        const order = searchParams.get('order')
        calls.push([order, searchParams.get('after')])
        return json({ logicalId: session.id, data: order === 'desc' ? [] : [reply], items: [opener], has_more: false })
      },
    })
    t.after(() => api.close())
    const { sessionId } = await api.prepare()
    const done = await api[method]({
      sessionId, turnId: method === 'send' ? token : turnId, text: 'question',
      signal: new AbortController().signal, onControl() {}, onEvent() {},
    })
    assert.equal(done.text, 'final')
    assert.deepEqual(calls, [['desc', null], ['asc', '104']])
    assert.equal(posts, method === 'send' ? 1 : 0)
  })
}

test('truncated items still require an exact root user message identity and a valid sequence', async () => {
  for (const change of [
    { itemId: opener.itemId + '0' }, { source: { agentId: 'child' } }, { kind: 'tool_call' },
    { payload: { _truncated: true, role: 'assistant' } }, { payload: { role: 'user', recovered: true } },
    { payload: { _truncated: 'true' } }, { truncated: false }, { seq: -1 }, { seq: 0.5 },
  ]) {
    const client = { async *pages() { yield { items: [{ ...opener, ...change }] } } }
    await assert.rejects(turnCursor(client, 'session', turnId), { status: 502 })
  }
  const frames = []
  const stream = observeTurn({ sessionId: 'session', turnId, after: 104, onEvent: (e) => frames.push(e) })
  stream.accept({ event: 'item', data: opener, id: '105' })
  stream.accept({ event: 'item', data: {
    kind: 'thought', itemId: 'itim_next', source: opener.source, seq: 106, payload: { text: 'ok' },
  }, id: '106' })
  assert.equal(stream.cursor(), 106)
  assert.equal(frames.at(-1).text, 'ok')
})

test('the 1 MiB input budget includes the UUID, JSON escaping and UTF-8 encoding of the durable item', () => {
  const send = (text) => validate('send', { turnId: token, sessionId: 'session', text })
  const prefix = '中文\n"\\🙂'
  const room = 1024 * 1024 - Buffer.byteLength(JSON.stringify({ role: 'user', inputId: token, text: prefix }))
  const exact = prefix + 'x'.repeat(room)
  send(exact)
  for (const text of [exact + 'x', 'x'.repeat(1024 * 1024), '"'.repeat(525000)]) {
    assert.throws(() => send(text), { status: 413 })
  }
})
