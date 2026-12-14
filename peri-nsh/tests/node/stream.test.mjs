import assert from 'node:assert/strict'
import test from 'node:test'
import { createAgentClient, protocolError } from '../../bridge/managed/agents.mjs'
import { events } from '../../bridge/managed/events.mjs'
import { errorBody } from '../../bridge/errors.mjs'

const collect = (chunks) => Array.fromAsync(events(chunks))
const invalid = { status: 502, message: protocolError().message }
const limit = 4 * 1024 * 1024

test('SSE keeps multibyte and multiline data across single-byte chunks and resets id and event', async () => {
  const encoded = Buffer.from(': hi\r\n\r\nid: 42\r\nevent: report\ndata: {\r\ndata: "text": "你好 🌍"}\n\r\ndata: {}\n\n')
  const bytes = Array.from(encoded, (_, i) => encoded.subarray(i, i + 1))
  assert.deepEqual(await collect(bytes), [
    { id: '42', event: 'report', data: { text: '你好 🌍' } },
    { id: undefined, event: undefined, data: {} },
  ])
})

test('SSE rejects malformed JSON, UTF-8 and frame shapes before dispatch', async () => {
  for (const data of ['null', '42', 'true', '"string"', '[]', '{', '{"type":"agent.session.turn.failed"}']) {
    await assert.rejects(collect([Buffer.from('data: ' + data + '\n\n')]), invalid)
  }
  await assert.rejects(collect([Buffer.from('event: item\ndata: {"kind":"thought"}\n\n')]), invalid)
  await assert.rejects(collect([Buffer.from('data: {"x":"'), Buffer.from([0xff]), Buffer.from('"}\n\n')]), invalid)
})

test('SSE bounds incomplete lines and complete frames in bytes, independently of chunk size', async () => {
  const data = 'data: {}\n\n'
  const full = Buffer.from(':'.repeat(limit - data.length - 1) + '\n' + data)
  assert.equal((await collect([Buffer.concat([full, full])])).length, 2)
  await assert.rejects(collect([Buffer.from(':'), full]), invalid)
  await assert.rejects(collect([Buffer.from('data: {"x":"' + '界'.repeat(Math.ceil(limit / 3)) + '"}\n\n')]), invalid)
  const chunk = Buffer.alloc(4096, 65)
  await assert.rejects(collect(Array(limit / chunk.length + 1).fill(chunk)), invalid)
})

test('invalid Mini JSON and network failures preserve private causes and distinct public errors', async (t) => {
  const secret = 'private-payload'
  const cause = new TypeError('fetch failed: ' + secret)
  let connected = true
  const client = createAgentClient({
    cwd: '/workspace', baseUrl: 'http://127.0.0.1:8080', apiKey: 'x'.repeat(32),
    async fetch() {
      if (!connected) throw cause
      return new Response(secret, { headers: { 'x-peri-swarm-contract': '1', 'content-type': 'application/json' } })
    },
  })
  t.after(() => client.close())
  await assert.rejects(client.list(), (error) => {
    assert.deepEqual(errorBody(error), { error: invalid.message })
    assert.ok(error.cause instanceof SyntaxError)
    assert.equal(JSON.stringify(error).includes(secret), false)
    return true
  })
  connected = false
  await assert.rejects(client.list(), (error) => {
    assert.equal(error.cause, cause)
    assert.match(error.message, /无法连接本机 Mini/)
    assert.equal(JSON.stringify(errorBody(error)).includes(secret), false)
    return true
  })
})
