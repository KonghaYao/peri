import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { join } from 'node:path'
import test from 'node:test'
import { startBridge } from '../../bridge/server.mjs'
import { createTransport } from '../../bridge/managed/transport.mjs'

const sessions = '/v1/agents/sessions'
const contract = { 'x-peri-swarm-contract': '1' }
const json = (value, status = 200) => Response.json(value, { headers: contract, status })

async function bridge(t, gateway) {
  const transport = createTransport({
    cwd: process.cwd(), apiKey: randomUUID(), baseUrl: 'http://127.0.0.1:8008',
    fetch: (url, options) => gateway(new URL(url).pathname, options),
  })
  const server = await startBridge({
    port: 0, transport, dotFile: join(process.cwd(), randomUUID() + '.json'),
  })
  t.after(() => server.close())
  const headers = { 'Content-Type': 'application/json', Authorization: 'Bearer ' + server.pairingCode }
  const post = (method, body, signal, extra) => fetch(server.origin + '/api/' + method, {
    headers: { ...headers, ...extra }, method: 'POST', body: JSON.stringify(body), signal,
  })
  headers['X-Peri-Instance'] = (await (await post('info', {})).json()).instanceId
  return post
}

test('same input recovers a lost receipt and the completed turn, never executing twice', async (t) => {
  const turnId = randomUUID(), turn_id = 'turn_input_' + turnId
  let row, lookup = 0, executed = 0
  const attempts = []
  const post = await bridge(t, (path, { headers, body }) => {
    if (path === sessions) {
      const fields = JSON.parse(body)
      row = { ...fields, id: fields.logicalId, lastItemSeq: 0 }
      return json(row, 201)
    }
    const base = sessions + '/' + row.id
    if (path === base) return ++lookup === 1 ? json({}, 503) : json(row)
    if (path === base + '/events') {
      if (!body) return new Response('', { headers: { ...contract, 'content-type': 'text/event-stream' } })
      const key = headers['Idempotency-Key']
      if (key !== turnId) return json({ error: { code: 'invalid_input' } }, 400)
      if (!attempts.includes(key + body)) executed++
      attempts.push(key + body)
      if (attempts.length === 1) throw new Error('lost acknowledgement after commit')
      return json({ accepted: true, mode: 'turn', disposition: 'existing', inputId: key }, 202)
    }
    if (path === base + '/items') return json({
      logicalId: row.id, has_more: false,
      items: [{ kind: 'message', source: { agentId: 'root' }, payload: { role: 'user' },
        itemId: 'itim_input_' + turnId, seq: 1 }],
      data: [{ type: 'message', role: 'assistant', turn_id, content: [{ text: 'one result' }] }],
    })
    if (path === base + '/turns/' + turn_id) return json({ id: turn_id, session_id: row.id, status: 'completed' })
    throw new Error('unexpected route')
  })
  const { sessionId } = await (await post('prepare', {})).json()
  const prompt = { sessionId, turnId, text: 'submit once' }
  async function send(body = prompt) {
    const res = await post('send', body)
    assert.equal(res.status, 200)
    return (await res.text()).trim().split('\n').map((line) => JSON.parse(line))
  }
  assert.equal((await send())[0].type, 'error')
  assert.equal(attempts.length, 0)
  assert.equal((await post('send', { ...prompt, text: 'different' })).status, 409)
  assert.equal((await post('send', { ...prompt, sessionId: 'other' })).status, 409)
  const [lost] = await send()
  assert.equal(lost.type, 'error')
  assert.equal(lost.code, undefined)
  for (let i = 0; i < 2; i++) {
    const frames = await send()
    assert.deepEqual(frames[0], { type: 'session', sessionId, existing: true })
    assert.deepEqual(frames.at(-1), { type: 'done', sessionId, stopReason: 'end_turn', text: 'one result' })
  }
  assert.equal(attempts.length, 3)
  assert.equal(executed, 1)
  const [rejected] = await send({ ...prompt, turnId: randomUUID() })
  assert.equal(rejected.code, 'INPUT_REJECTED')
})

test('closing prepare releases the foreground slot and reattaches the same committed session',
  { timeout: 5000 }, async (t) => {
    const entered = Promise.withResolvers(), aborted = Promise.withResolvers()
    const ids = new Set()
    const post = await bridge(t, (path, { body, signal }) => {
      if (path !== sessions) throw new Error('unexpected route')
      const fields = JSON.parse(body)
      if (ids.has(fields.logicalId)) return json({ ...fields, id: fields.logicalId })
      ids.add(fields.logicalId)
      entered.resolve()
      return new Promise((_, reject) => signal.addEventListener('abort', () => {
        reject(signal.reason)
        aborted.resolve()
      }, { once: true }))
    })
    const key = { 'Idempotency-Key': Date.now() + '-' + randomUUID() }
    const controller = new AbortController()
    const first = post('prepare', { title: 'test' }, controller.signal, key)
    await entered.promise
    controller.abort()
    await assert.rejects(first, { name: 'AbortError' })
    await aborted.promise
    const retry = await post('prepare', { title: 'test' }, undefined, key)
    assert.equal(retry.status, 200)
    assert.equal((await retry.json()).sessionId, [...ids][0])
    assert.equal(ids.size, 1)
    assert.equal((await post('prepare', {}, undefined, { 'Idempotency-Key': 'bad' })).status, 400)
  })

for (const phase of ['scope lookup', 'items']) {
  test('closing tools interrupts Mini ' + phase, { timeout: 5000 }, async (t) => {
    const entered = Promise.withResolvers(), aborted = Promise.withResolvers()
    let row
    const post = await bridge(t, (path, { body, signal }) => {
      if (path === sessions) {
        const fields = JSON.parse(body)
        row = { ...fields, id: fields.logicalId }
        return json(row, 201)
      }
      if (phase === 'items' && !path.endsWith('/items')) return json(row)
      entered.resolve()
      return new Promise((_, reject) => signal.addEventListener('abort', () => {
        reject(signal.reason)
        aborted.resolve()
      }, { once: true }))
    })
    const controller = new AbortController()
    const tools = post('tools', await (await post('prepare', {})).json(), controller.signal)
    await entered.promise
    controller.abort()
    await assert.rejects(tools, { name: 'AbortError' })
    await aborted.promise
  })
}
