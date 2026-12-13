import { test } from 'node:test'
import { spawn } from 'node:child_process'
import assert from 'node:assert/strict'
import { cp, mkdtemp, mkdir, readFile, realpath, rm, symlink, writeFile } from 'node:fs/promises'
import { createServer, request } from 'node:http'
import { once } from 'node:events'
import { setTimeout as wait } from 'node:timers/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { startBridge } from '../bridge/server.mjs'
import { connectMini } from '../bridge/mini.mjs'

const content = { 'Content-Type': 'application/json' }

async function setup(t, transport = {}, args = {}) {
  const config = await mkdtemp(join(tmpdir(), 'peri-nsh-config-'))
  t.after(() => rm(config, { force: true, recursive: true }))
  const bridge = await startBridge({
    port: 0,
    dotFile: join(config, 'workspaces.json'),
    transport: { async close() {}, ...transport },
    ...args,
  })
  t.after(() => bridge.close())
  const { origin, pairingCode } = bridge
  const headers = { ...content, Origin: origin, 'X-Peri-Client': 'nsh-1', Authorization: 'Bearer ' + pairingCode }
  const post = (method, body = {}, extra = {}) =>
    fetch(origin + '/api/' + method, {
      method: 'POST',
      headers,
      body: JSON.stringify(body),
      ...extra,
    })
  const info = await post('info')
  headers['X-Peri-Instance'] = (await info.json()).instanceId
  return { ...bridge, origin, pairingCode, post, headers }
}

function raw(origin, path, headers) {
  return new Promise((resolve, reject) => {
    const req = request(origin, { path, headers }, (res) => {
      res.resume()
      resolve(res.statusCode)
    })
    req.once('error', reject)
    req.end()
  })
}

async function status(response, expected) {
  const res = await response
  assert.equal(res.status, expected)
  assert.equal(res.headers.get('Access-Control-Allow-Origin'), null)
  const body = await res.json()
  if (expected >= 400) assert.ok(typeof body.error === 'string' && body.error.length)
  return body
}

async function* frames(res) {
  assert.equal(res.status, 200)
  assert.match(res.headers.get('Content-Type'), /^application\/x-ndjson/)
  let pending = ''
  for await (const chunk of res.body.pipeThrough(new TextDecoderStream())) {
    pending += chunk
    let newline
    while ((newline = pending.indexOf('\n')) !== -1) {
      yield JSON.parse(pending.slice(0, newline))
      pending = pending.slice(newline + 1)
    }
  }
  assert.equal(pending, '')
}

test('the browser needs a matching Host, Origin and client header', async (t) => {
  const { post, origin, headers, pairingCode } = await setup(t)
  const info = await status(post('info'), 200)
  assert.equal(info.version, '1')
  assert.equal(info.backend, 'mini')
  assert.equal(info.miniMode, 'external')
  assert.equal(info.cwd, process.cwd())
  assert.ok(!JSON.stringify(info).includes(pairingCode))
  assert.equal(await raw(origin, '/', { Host: 'localhost' }), 403)
  await status(fetch(origin + '/api/info'), 405)
  await status(post('info', {}, { method: 'OPTIONS' }), 405)
  await status(post('info', {}, { headers: { ...content, Origin: origin } }), 403)
  await status(post('info', {}, { headers: { ...headers, Origin: 'null' } }), 403)
  await status(post('info', {}, { headers: { ...headers, Origin: 'http://localhost' } }), 403)
  await status(post('info', {}, { headers: { ...headers, 'sec-fetch-site': 'cross-site' } }), 403)
  await status(post('info', {}, { headers: { ...headers, 'Content-Type': 'text/plain' } }), 415)
  await status(post('info', {}, { headers: { ...headers, 'Content-Encoding': 'gzip' } }), 415)
})

test('same-origin web requests require this launch’s secret, including discovery', async (t) => {
  const one = await setup(t)
  const two = await setup(t)
  const { Authorization, ...bare } = one.headers
  for (const method of ['info', 'list', 'send', 'permission', 'answer', 'desktop']) {
    const denied = await one.post(method, {}, { headers: bare })
    assert.equal(denied.headers.get('X-Peri-Web-Session'), null)
    await status(denied, 401)
  }
  const paired = await one.post('info')
  const session = paired.headers.get('X-Peri-Web-Session')
  assert.ok(session && session !== one.pairingCode)
  assert.ok(!JSON.stringify(await status(paired, 200)).includes(session))
  const resumed = { ...bare, Authorization: 'Bearer ' + session }
  await status(one.post('info', {}, { headers: resumed }), 200)
  await status(two.post('info', {}, { headers: { ...two.headers, Authorization } }), 401)
  await status(two.post('info', {}, { headers: { ...two.headers, Authorization: resumed.Authorization } }), 401)
  await status(one.post('info', {}, { headers: { ...content, Authorization: resumed.Authorization } }), 401)
  const native = await one.post('info', {}, { headers: { ...content, Authorization } })
  assert.equal(native.headers.get('X-Peri-Web-Session'), null)
  await status(native, 200)
})

test('desktop pairing is per launch and never authorizes a cross-origin page', async (t) => {
  const one = await setup(t)
  const two = await setup(t)
  const headers = { ...content, Authorization: 'Bearer ' + one.pairingCode }
  await status(one.post('info', {}, { headers: content }), 401)
  await status(one.post('info', {}, { headers }), 200)
  await status(two.post('info', {}, { headers }), 401)
  await status(one.post('info', {}, { headers: { ...headers, Origin: two.origin } }), 403)
})

test('web distribution serves the packaged runtime, never adjacent or hidden files', async (t) => {
  const temp = await mkdtemp(join(tmpdir(), 'peri-nsh-static-'))
  t.after(() => rm(temp, { force: true, recursive: true }))
  const dist = join(temp, 'app')
  await mkdir(dist)
  await writeFile(join(dist, 'index.html'), '<p>Peri</p>')
  await writeFile(join(dist, 'nsh.wasm'), 'wasm')
  await writeFile(join(dist, '.hidden.js'), 'private')
  await writeFile(join(temp, 'outside.js'), 'external')
  if (process.platform !== 'win32') await symlink(join(temp, 'outside.js'), join(dist, 'link.js'))
  const { origin } = await setup(t, {}, { dist })
  if (process.platform !== 'win32') {
    await symlink('loop.js', join(dist, 'loop.js'))
    const broken = await fetch(origin + '/loop.js')
    assert.equal(broken.status, 500)
    assert.ok(!(await broken.text()).includes(temp))
  }
  const root = await fetch(origin + '/?demo=1')
  assert.match(root.headers.get('Content-Security-Policy'), /wasm-unsafe-eval/)
  assert.equal(root.headers.get('X-Content-Type-Options'), 'nosniff')
  assert.equal(await root.text(), '<p>Peri</p>')
  const wasm = await fetch(origin + '/nsh.wasm', { method: 'HEAD' })
  assert.equal(wasm.headers.get('Content-Type'), 'application/wasm')
  assert.equal(wasm.headers.get('Content-Length'), '4')
  assert.equal(await wasm.text(), '')
  for (const path of [
    '/link.js',
    '/../outside.js',
    '/%2e%2e%2foutside.js',
    '/.hidden.js',
    '//outside.js',
    '/nsh.wasm%00.js',
    '/index.html.js',
    '/.env',
  ]) {
    assert.equal(await raw(origin, path), 404, path)
  }
})

test('bounded, typed JSON is checked before dispatch', async (t) => {
  let calls = 0
  const { post } = await setup(t, {
    async send() {
      calls++
    },
  })
  await status(post('unknown'), 404)
  await status(post('info', {}, { body: '{"incomplete":' }), 400)
  await status(post('info', {}, { body: new Uint8Array([255]) }), 400)
  await status(post('list', { cursor: 'a'.repeat(65536) }), 413)
  const chunks = new ReadableStream({
    start(stream) {
      stream.enqueue(new Uint8Array(65536))
      stream.enqueue(new Uint8Array(1))
      stream.close()
    },
  })
  await status(post('list', {}, { body: chunks, duplex: 'half' }), 413)
  await status(post('prepare', { sessionId: 42 }), 400)
  await status(post('load'), 400)
  const lookup = { sessionId: 's', query: 'abc', index: 0 }
  for (const cursor of [null, 123, '', 'x'.repeat(2049)]) {
    await status(post('load', { sessionId: 's', cursor }), 400)
  }
  for (const query of [null, 123, '  ', 'x'.repeat(4097)]) {
    await status(post('search', { ...lookup, query }), 400)
    await status(post('contains', { sessionId: 's', query }), 400)
  }
  for (const index of [undefined, '1', -1, 0.1, Number.MAX_SAFE_INTEGER + 1]) {
    await status(post('search', { ...lookup, index }), 400)
  }
  await status(post('load', { sessionId: 's', all: true }), 400)
  await status(post('export', lookup), 400)
  await status(post('export'), 400)
  await status(post('cancel', []), 400)
  const prompt = { turnId: 'request1', sessionId: 's', text: 'Hello' }
  await status(post('send', { ...prompt, text: '中'.repeat(350_000) }), 413)
  await status(post('resume', { ...prompt }), 400)
  await status(post('resume', { turnId: 'a/b', sessionId: 's' }), 400)
  await status(post('prepare', { model: '中'.repeat(86) }), 400)
  await status(post('prepare', { model: 'x', sessionId: 's' }), 400)
  await status(post('prepare', { title: 't', sessionId: 's' }), 400)
  await status(post('prepare', { title: 't'.repeat(129) }), 400)
  for (const field of ['cwd', 'apiKey', 'baseUrl', 'desktop', 'port', 'offline', 'command', 'env']) {
    await status(post('info', { [field]: 'override' }), 400)
    await status(post('prepare', { [field]: 'override' }), 400)
  }
  for (const name of ['plugins', 'installations', 'configurePlugin', 'mcp', 'start', 'stop']) {
    await status(post(name), 404)
  }
  for (const bad of [
    { cwd: '/' },
    { command: 'other' },
    { model: 'other' },
    { sessionId: undefined },
    { turnId: 'invalid/id' },
    { images: [{ mimeType: 'image/png', data: 'YQ==' }] },
    { images: [{}] },
    { text: ' ' },
    { images: Array(9).fill({}) },
    { images: [{ mimeType: 'image/png', data: '??==' }] },
    { images: [{ mimeType: 'text/html', data: 'YQ==' }] },
    { pluginIds: [null] },
    { turnId: '' },
    { turnId: 'a\nb' },
  ]) {
    await status(post('send', { ...prompt, ...bad }), 400)
  }
  assert.equal(calls, 0)
})

test('typed methods forward only the arguments each action needs', async (t) => {
  const { post } = await setup(t, {
    async list({ cursor }) {
      return { sessions: [], nextCursor: cursor }
    },
    async prepare(id) {
      return { sessionId: id ?? 'new' }
    },
    async load(id) {
      return { sessionId: id, messages: [] }
    },
    async tools(id) {
      return [{ id }]
    },
  })
  assert.deepEqual(await status(post('list', { cursor: 'b' }), 200), { sessions: [], nextCursor: 'b', dotSessionId: '' })
  assert.deepEqual(await status(post('prepare'), 200), { sessionId: 'new' })
  assert.deepEqual(await status(post('load', { sessionId: 'c' }), 200), { sessionId: 'c', messages: [] })
  assert.deepEqual(await status(post('tools', { sessionId: 'one' }), 200), [{ id: 'one' }])
  await status(post('tools'), 400)
  await status(post('tools', { sessionId: '' }), 400)
})

test('history routes forward typed page requests and cancel work on disconnect', { timeout: 5000 }, async (t) => {
  const started = Promise.withResolvers()
  const stopped = Promise.withResolvers()
  const { post } = await setup(t, {
    async load(sessionId, { cursor }) {
      return { sessionId, older: cursor }
    },
    async search(sessionId, { query, index }, signal) {
      started.resolve({ sessionId, query, index })
      await once(signal, 'abort')
      stopped.resolve()
      signal.throwIfAborted()
    },
    async contains(sessionId, { query }) {
      return { sessionId, matched: query === 'ok' }
    },
    async export(sessionId) {
      return { sessionId, messages: [] }
    },
  })
  const sessionId = 'c'
  assert.deepEqual(await status(post('load', { sessionId, cursor: 'more' }), 200), { sessionId, older: 'more' })
  assert.deepEqual(await status(post('contains', { sessionId, query: 'ok' }), 200), { sessionId, matched: true })
  assert.deepEqual(await status(post('export', { sessionId }), 200), { sessionId, messages: [] })
  const control = new AbortController()
  const lookup = { sessionId, query: '回读', index: 4 }
  const pending = post('search', lookup, { signal: control.signal })
  assert.deepEqual(await started.promise, lookup)
  control.abort()
  await assert.rejects(pending, { name: 'AbortError' })
  await stopped.promise
})

test('a new session accepts only title and model from the caller', async (t) => {
  const calls = []
  const { post } = await setup(t, {
    async prepare(...args) {
      calls.push(args)
      return { sessionId: 'new' }
    },
  })
  await status(post('prepare', { title: 'Title', model: 'test-model' }), 200)
  await status(post('prepare', { sessionId: 'known' }), 200)
  assert.deepEqual(calls.map((args) => args.slice(0, 3)), [[undefined, 'Title', 'test-model'], ['known', undefined, undefined]])
  assert.ok(calls.every((args) => args[3].signal instanceof AbortSignal))
})

const sessionReads = {
  async list() { return { sessions: [{ sessionId: 'other' }] } },
  async load(sessionId) { return { sessionId, messages: [{ text: 'saved' }] } },
  async tools(sessionId) { return { sessionId, tools: ['Read'] } },
}

async function checkDuringStream(post) {
  const [list, history, tools] = await Promise.all([
    status(post('list'), 200),
    status(post('load', { sessionId: 'other' }), 200),
    status(post('tools', { sessionId: 'other' }), 200),
  ])
  assert.deepEqual(list.sessions, [{ sessionId: 'other' }])
  assert.deepEqual(history, { sessionId: 'other', messages: [{ text: 'saved' }] })
  assert.deepEqual(tools, { sessionId: 'other', tools: ['Read'] })
  await status(post('prepare'), 409)
  await status(post('dot'), 409)
  await status(post('send', { sessionId: 'other', turnId: 'turn_input_b', text: 'test' }), 409)
  await status(post('resume', { sessionId: 'other', turnId: 'turn_input_c' }), 409)
}

test('streaming allows cross-session reads while permission and answer controls wait for the gateway', async (t) => {
  const calls = []
  const confirmed = Promise.withResolvers()
  const body = { sessionId: 's', turnId: 'turn_input_a', text: 'hello' }
  const { post } = await setup(t, {
    ...sessionReads,
    async send({ onEvent, onControl, signal, ...prompt }) {
      assert.deepEqual(prompt, body)
      onControl(async (method, request) => {
        calls.push([method, request])
        if (method === 'permission') {
          onEvent({ type: 'question', requestId: 'q', title: '选择', questions: [] })
        } else {
          confirmed.resolve()
        }
      })
      onEvent({ type: 'permission', requestId: 'p', title: '读取文件', options: [{ id: 'approve' }, { id: 'deny' }] })
      await confirmed.promise
      onEvent({ type: 'delta', text: '内容' })
      return { sessionId: 's', text: '内容', stopReason: 'end_turn' }
    },
  })
  const stream = frames(await post('send', body))
  assert.equal((await stream.next()).value.type, 'permission')
  await status(post('send', body), 409)
  await status(post('resume', { sessionId: 's', turnId: body.turnId }), 409)
  await checkDuringStream(post)
  await status(post('tools', { sessionId: 's' }), 200)
  await status(post('cancel', { turnId: 'wrong' }), 409)
  const reply = { turnId: body.turnId, requestId: 'p', optionId: 'approve' }
  await status(post('permission', { ...reply, optionId: 'unknown' }), 400)
  await status(post('permission', reply), 200)
  assert.equal((await stream.next()).value.type, 'question')
  const answer = { turnId: body.turnId, requestId: 'q', action: 'accept', content: { a: 'yes', b: ['A'] } }
  for (const extra of [{ action: 'other' }, { content: [] }, { content: { a: [1] } }, { content: undefined }]) {
    await status(post('answer', { ...answer, ...extra }), 400)
  }
  await status(post('answer', answer), 200)
  assert.deepEqual(calls, [['permission', reply], ['answer', answer]])
  assert.deepEqual((await stream.next()).value, { type: 'delta', text: '内容' })
  assert.equal((await stream.next()).value.type, 'done')
  assert.ok((await stream.next()).done)
  await status(post('answer', answer), 409)
  await status(post('send', { ...body, text: 'other input' }), 409)
})

test('resume follows an existing turn and cancellation waits for the gateway response', async (t) => {
  const pending = Promise.withResolvers()
  const body = { sessionId: 's', turnId: 'turn_input_resume' }
  const { post } = await setup(t, {
    ...sessionReads,
    async resume({ onControl, onEvent, sessionId, turnId }) {
      assert.deepEqual({ sessionId, turnId }, body)
      onControl(async (method) => {
        assert.equal(method, 'cancel')
        pending.resolve()
      })
      onEvent({ type: 'delta', text: 'partial' })
      await pending.promise
      return { sessionId, text: 'partial', stopReason: 'cancelled' }
    },
  })
  const stream = frames(await post('resume', body))
  assert.equal((await stream.next()).value.type, 'delta')
  await checkDuringStream(post)
  await status(post('cancel', { turnId: body.turnId }), 200)
  assert.equal((await stream.next()).value.stopReason, 'cancelled')
  assert.ok((await stream.next()).done)
  await status(post('cancel', { turnId: body.turnId }), 409)
})

test('disconnect aborts a pending turn and releases the exclusive slot', { timeout: 5000 }, async (t) => {
  const stop = Promise.withResolvers()
  const { post } = await setup(t, {
    async send({ signal, onEvent }) {
      onEvent({ type: 'delta', text: 'first' })
      await new Promise((resolve) => signal.addEventListener('abort', resolve, { once: true }))
      stop.resolve()
      signal.throwIfAborted()
    },
    async list() {
      return { sessions: [] }
    },
  })
  const res = await post('send', { sessionId: 's', turnId: 'disconnect', text: 'first' })
  const reader = res.body.getReader()
  assert.ok((await reader.read()).value.byteLength)
  await reader.cancel()
  await stop.promise
  await status(post('list'), 200)
})

test('failure before sending returns JSON and a streaming failure terminates once', async (t) => {
  const { post } = await setup(t, {
    async list() {
      throw new Error('会话读取失败')
    },
    async send() {
      throw new Error('模型错误')
    },
  })
  assert.equal((await status(post('list'), 502)).error, '会话读取失败')
  const stream = frames(await post('send', { sessionId: 's', turnId: 'e', text: 'test' }))
  assert.deepEqual((await stream.next()).value, { type: 'error', error: '模型错误' })
  assert.ok((await stream.next()).done)
})

test('desktop starts only the preconfigured executable and accepts no arguments', async (t) => {
  const off = await setup(t)
  await status(off.post('desktop'), 503)
  const { post } = await setup(t, {}, { desktop: process.execPath })
  await status(post('desktop', { command: 'bad' }), 400)
  await status(post('desktop', { args: ['--invalid'] }), 400)
  assert.deepEqual(await status(post('desktop'), 200), { opened: true })
})

test('shutdown is idempotent and releases the transport once', async (t) => {
  let calls = 0
  const { close } = await setup(t, {
    async close() {
      calls++
    },
  })
  await Promise.all([close(), close()])
  assert.equal(calls, 1)
})

test('a stalled reader has a bounded write queue and does not block the next turn', async (t) => {
  let attempts = 0
  const { post } = await setup(t, {
    async send({ signal, onEvent }) {
      // One tick of output without yielding to the network simulates a backed-up client.
      const text = 'A'.repeat(65536)
      while (!signal.aborted && attempts++ < 256) onEvent({ type: 'delta', text })
      signal.throwIfAborted()
      return { sessionId: 's', text: '', stopReason: 'end_turn' }
    },
    async list() {
      return { sessions: [] }
    },
  })
  const stream = frames(await post('send', { sessionId: 's', turnId: 'slow', text: 'first' }))
  let terminal
  for await (const event of stream) terminal = event
  assert.ok(attempts < 256)
  assert.equal(terminal.type, 'error')
  assert.match(terminal.error, /读取过慢/)
  await status(post('list'), 200)
})

test('shutdown aborts the stream and closes the HTTP listener', { timeout: 5000 }, async (t) => {
  const decision = Promise.withResolvers()
  const { post, close, origin } = await setup(t, {
    async send({ signal, onEvent }) {
      onEvent({ type: 'delta', text: 'active' })
      signal.addEventListener('abort', decision.resolve, { once: true })
      await decision.promise
      signal.throwIfAborted()
    },
  })
  const response = await post('send', { sessionId: 's', turnId: 'shutdown', text: 'go' })
  const reader = response.body.getReader()
  await reader.read()
  await close()
  await decision.promise
  await assert.rejects(fetch(origin))
})

test('a port collision fails without leaking the transport', async (t) => {
  const one = await setup(t)
  let closed = false
  await assert.rejects(
    startBridge({
      port: Number(new URL(one.origin).port),
      transport: {
        async close() {
          closed = true
        },
      },
    }),
    { code: 'EADDRINUSE' },
  )
  assert.equal(closed, true)
  await status(one.post('info'), 200)
})

test('a restart on the same port cannot redirect a stale tab to a new workspace', async (t) => {
  const first = await setup(t)
  const client = { ...first.headers, 'X-Peri-Client': 'nsh-1' }
  delete client['X-Peri-Instance']
  const prior = await status(first.post('info', {}, { headers: { ...client, Connection: 'close' } }), 200)
  assert.ok(prior.instanceId)
  assert.notEqual(prior.instanceId, first.pairingCode)
  await first.close()
  const cwd = await mkdtemp(join(tmpdir(), 'peri-nsh-next-'))
  t.after(() => rm(cwd, { recursive: true, force: true }))
  let calls = 0
  const next = await setup(
    t,
    {
      async list() {
        calls++
        return { sessions: [] }
      },
      async send() {
        calls++
      },
    },
    { cwd, port: Number(new URL(first.origin).port) },
  )
  const expired = { ...client, 'X-Peri-Instance': prior.instanceId }
  await status(next.post('info', {}, { headers: expired }), 401)
  client.Authorization = 'Bearer ' + next.pairingCode
  const stale = { ...client, 'X-Peri-Instance': prior.instanceId }
  const current = await status(next.post('info', {}, { headers: stale }), 200)
  assert.notEqual(current.instanceId, prior.instanceId)
  assert.notEqual(current.cwd, prior.cwd)
  for (const path of ['list', 'load', 'search', 'contains', 'export',
    'send', 'prepare', 'tools', 'resume', 'cancel', 'permission', 'answer', 'desktop']) {
    await status(next.post(path, {}, { headers: expired }), 401)
    for (const headers of [stale, client]) {
      const error = await status(next.post(path, {}, { headers }), 409)
      assert.match(error.error, /重新连接/)
      assert.ok(!error.error.includes(current.instanceId))
    }
  }
  // No older web marker can bypass the instance binding.
  await status(next.post('list', {}, { headers: { ...stale, 'X-Peri-Client': 'nsh' } }), 403)
  assert.equal(calls, 0)
  const headers = { ...client, 'X-Peri-Instance': current.instanceId }
  await status(next.post('list', {}, { headers }), 200)
  assert.equal(calls, 1)
})

test('desktop clients need both the pairing code and the bound instance', async (t) => {
  const { post, pairingCode } = await setup(t, {
    async list() {
      return { sessions: [] }
    },
  })
  const bare = { ...content, 'X-Peri-Client': 'nsh-1' }
  const paired = { ...bare, Authorization: 'Bearer ' + pairingCode }
  const { instanceId } = await status(post('info', {}, { headers: paired }), 200)
  assert.ok(instanceId)
  await status(post('list', {}, { headers: { ...bare, 'X-Peri-Instance': instanceId } }), 401)
  await status(post('list', {}, { headers: paired }), 409)
  await status(post('list', {}, { headers: { ...paired, 'X-Peri-Instance': 'stale' } }), 409)
  await status(post('list', {}, { headers: { ...paired, 'X-Peri-Instance': instanceId } }), 200)
})

test('a prompt upload reserves the bridge until its body is read', { timeout: 5000 }, async (t) => {
  const { origin, headers, post } = await setup(t, {
    async prepare() {
      return { sessionId: 's' }
    },
    async send() {
      return { sessionId: 's', text: 'ok', stopReason: 'end_turn' }
    },
  })
  const pending = request(origin + '/api/send', {
    method: 'POST',
    headers: { ...headers, Expect: '100-continue' },
  })
  const ready = Promise.withResolvers()
  const finished = Promise.withResolvers()
  pending.once('continue', ready.resolve)
  pending.once('error', ready.reject)
  pending.once('response', (res) => {
    res.resume()
    finished.resolve(res.statusCode)
  })
  pending.flushHeaders()
  await ready.promise
  try {
    await status(post('prepare'), 409)
    await status(post('info'), 200)
  } finally {
    pending.end(JSON.stringify({ sessionId: 's', turnId: 'upload', text: 'hello' }))
  }
  assert.equal(await finished.promise, 200)
  await status(post('prepare'), 200)
})

test('continuing detached history loads the same session without a fork', async (t) => {
  const attempts = []
  const { post } = await setup(t, {
    async prepare(sessionId) {
      attempts.push(['prepare', sessionId])
      return { sessionId: sessionId ?? 'new', models: [], efforts: [], model: '', effort: '' }
    },
    async send({ sessionId, onEvent }) {
      attempts.push(['send', sessionId])
      onEvent({ type: 'session', sessionId })
      return { sessionId, text: 'ok', stopReason: 'end_turn' }
    },
  })
  const existing = { sessionId: 'saved' }
  const prepared = await status(post('prepare', existing), 200)
  assert.equal(prepared.sessionId, 'saved')
  assert.equal('forkedFrom' in prepared, false)
  const accepted = frames(await post('send', { ...existing, turnId: 'continued', text: 'go' }))
  assert.deepEqual((await accepted.next()).value, { type: 'session', sessionId: 'saved' })
  assert.equal((await accepted.next()).value.type, 'done')
  assert.ok((await accepted.next()).done)
  assert.deepEqual(attempts, [
    ['prepare', 'saved'],
    ['send', 'saved'],
  ])
  await status(post('prepare', { ...existing, allowFork: true }), 400)
  await status(post('send', { ...existing, turnId: 'legacy', text: 'go', allowFork: true }), 400)
})

test('stale preparation and tool context return recoverable conflicts', async (t) => {
  const stale = (code) => {
    throw Object.assign(new Error('会话已切换'), { code })
  }
  const { post } = await setup(t, {
    async prepare() {
      stale('PERI_SCOPE')
    },
    async tools() {
      stale('PERI_SESSION')
    },
  })
  for (const [method, code] of [
    ['prepare', 'PERI_SCOPE'],
    ['tools', 'PERI_SESSION'],
  ]) {
    const result = await status(post(method, { sessionId: 'stale' }), 409)
    assert.equal(result.code, code)
  }
})

const miniKey = 'local-key-not-for-the-client'

async function miniServer(t, route) {
  const server = createServer(route)
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  t.after(() => {
    server.closeAllConnections()
    server.close()
  })
  return {
    PERI_NSH_MINI_URL: 'http://127.0.0.1:' + server.address().port,
    PERI_SWARM_API_KEY: miniKey,
  }
}

test('external Mini checks health and authenticated access, never starts or stops the server', async (t) => {
  const requests = []
  const env = await miniServer(t, (req, res) => {
    requests.push([req.url, req.headers.authorization])
    res.setHeader('x-peri-swarm-contract', '1')
    res.end(JSON.stringify({ status: 'ok', data: [], has_more: false }))
  })
  const connection = await connectMini({ env })
  assert.equal(connection.mode, 'external')
  assert.deepEqual(requests, [
    ['/healthz', undefined],
    ['/v1/agents/sessions?limit=1', 'Bearer ' + miniKey],
  ])
  await assert.rejects(connection.fetch('http://127.0.0.1:1/other'), /地址/)
  await connection.close()
  assert.ok((await fetch(env.PERI_NSH_MINI_URL + '/healthz')).ok)
})

test('invalid addresses, redirects, bad health and bad credentials fail closed', async (t) => {
  for (const url of ['https://127.0.0.1:8080', 'http://localhost:8080', 'http://127.0.0.1:0',
    'http://127.0.0.1:65536', 'http://127.0.0.1:8080/?test', 'http://127.0.0.1:8080@elsewhere']) {
    await assert.rejects(connectMini({ env: { PERI_NSH_MINI_URL: url, PERI_SWARM_API_KEY: miniKey } }), /URL/)
  }
  let scenario = 'redirect'
  let leaked = false
  const env = await miniServer(t, (req, res) => {
    if (req.url === '/sink') leaked = true
    if (req.url === '/healthz') {
      res.end(JSON.stringify({ status: scenario === 'unhealthy' ? 'unavailable' : 'ok' }))
    } else {
      res.writeHead(scenario === 'redirect' ? 302 : 401, { Location: '/sink' })
      res.end('secret: ' + miniKey)
    }
  })
  await assert.rejects(connectMini({ env: { ...env, PERI_SWARM_API_KEY: '' } }), /API_KEY/)
  await assert.rejects(connectMini({ env }), /会话接口/)
  assert.equal(leaked, false)
  scenario = 'unhealthy'
  await assert.rejects(connectMini({ env }), /healthz/)
  scenario = 'unauthorized'
  await assert.rejects(connectMini({ env }), (error) => /API_KEY/.test(error.message) && !error.message.includes(miniKey))
})

async function supervisorFixture(t) {
  const root = await mkdtemp(join(tmpdir(), 'mini-owner-'))
  t.after(() => rm(root, { force: true, recursive: true }))
  const env = { PATH: root, PERI_MINI_DATA: root }
  await writeFile(join(root, 'env'), "PERI_SWARM_API_KEY='" + miniKey + "'\n", { mode: 0o600 })
  // Use a real child and signals. The fake Python executable only implements
  // the supervisor ownership contract, never launching a database or gateway.
  await writeFile(join(root, 'python3'), '#!' + process.execPath + '\n' + [
    "const fs = require('node:fs')",
    "const path = require('node:path')",
    "const file = name => path.join(process.env.PERI_MINI_DATA, name)",
    "const state = file('supervisor.json')",
    "fs.writeFileSync(file('args'), JSON.stringify(process.argv.slice(2)))",
    "if (fs.existsSync(state)) process.exit(0)",
    "process.on('SIGTERM', () => { fs.writeFileSync(file('stopped'), String(process.pid)); if (process.env.CRASH) process.kill(process.pid, 'SIGKILL'); else process.exit(Number(process.env.EXIT || 0)) })",
    "const data = {run:'fixture-run',pid:process.pid,phase:process.env.STALL ? 'starting':'ready'}",
    "fs.writeFileSync(state, JSON.stringify(data), {mode:0o600})",
    "setInterval(() => {}, 1000)",
  ].join('\n'), { mode: 0o700 })
  return { root, env, state: join(root, 'supervisor.json'), stopped: join(root, 'stopped') }
}

test('managed Mini starts the repository supervisor, reuses a ready instance and checks run identity', {
  skip: process.platform === 'win32', timeout: 8000,
}, async (t) => {
  const { root, env, state, stopped } = await supervisorFixture(t)
  const send = async (url, options) => {
    assert.ok(url.startsWith('http://127.0.0.1:8080/'))
    if (!url.endsWith('/healthz')) assert.equal(options.headers.Authorization, 'Bearer ' + miniKey)
    return Response.json({ status: 'ok' }, { headers: { 'x-peri-swarm-contract': '1' } })
  }
  const owner = await connectMini({ env, offline: true, send })
  try {
    assert.equal(owner.mode, 'managed')
    const args = JSON.parse(await readFile(join(root, 'args'), 'utf8'))
    assert.equal(args[2], fileURLToPath(new URL('../../scripts/mini.py', import.meta.url)))
    assert.deepEqual(args.slice(3), ['up', '--offline'])
    const guest = await connectMini({ env, send })
    assert.equal(guest.exited, undefined)
    await guest.close()
    await assert.rejects(readFile(stopped), { code: 'ENOENT' })
    const old = JSON.parse(await readFile(state, 'utf8'))
    await writeFile(state, JSON.stringify({ ...old, run: 'different', pid: process.pid }))
    await assert.rejects(owner.fetch(owner.baseUrl + '/v1/agents/sessions'), /实例已变化/)
    await owner.close()
    assert.equal(await readFile(stopped, 'utf8'), String(old.pid))
  } finally {
    await owner.close()
  }
})

test('owned Mini reports abnormal drain and preserves the startup failure', {
  skip: process.platform === 'win32', timeout: 10000,
}, async (t) => {
  const send = async () => Response.json({ status: 'ok' }, { headers: { 'x-peri-swarm-contract': '1' } })
  for (const fault of [{ EXIT: '7' }, { CRASH: '1' }]) {
    const { env } = await supervisorFixture(t)
    const owner = await connectMini({ env: { ...env, ...fault }, send })
    await assert.rejects(owner.close(), fault.EXIT ? /异常退出（7）/ : /异常退出（SIGKILL）/)
  }
  const { env } = await supervisorFixture(t)
  await assert.rejects(connectMini({ env: { ...env, EXIT: '6' }, send: async () => Response.json({}) }),
    (error) => error instanceof AggregateError && /healthz/.test(error.cause.message) &&
      /异常退出（6）/.test(error.errors[1].message))
})

test('managed credentials use the same one-word quoting as Mini', { skip: process.platform === 'win32' }, async (t) => {
  const { root, env } = await supervisorFixture(t)
  await writeFile(join(root, 'env'), 'PERI_SWARM_API_KEY=  "local-key-not-"for-\\the-client  \n')
  const owner = await connectMini({ env, send: async (_, options) => {
    if (options.headers) assert.equal(options.headers.Authorization, 'Bearer ' + miniKey)
    return Response.json({ status: 'ok' }, { headers: { 'x-peri-swarm-contract': '1' } })
  } })
  await owner.close()
})

test('failed readiness and startup cancellation release only the owned foreground process', {
  skip: process.platform === 'win32', timeout: 8000,
}, async (t) => {
  const send = async () => Response.json({ status: 'failed' })
  const failed = await supervisorFixture(t)
  await assert.rejects(connectMini({ env: failed.env, send }), /healthz/)
  assert.ok(await readFile(failed.stopped, 'utf8'))
  const pending = await supervisorFixture(t)
  const controller = new AbortController()
  const startup = connectMini({ send, env: { ...pending.env, STALL: '1' }, signal: controller.signal })
  for (let i = 0; i < 50; i++) {
    if (await readFile(pending.state, 'utf8').catch(() => null)) break
    await wait(50)
  }
  controller.abort()
  await assert.rejects(startup, { name: 'AbortError' })
  assert.ok(await readFile(pending.stopped, 'utf8'))
})

test('launching the native UI cannot inherit Mini or provider credentials', async (t) => {
  const root = await mkdtemp(join(tmpdir(), 'desktop-env-'))
  t.after(() => rm(root, { force: true, recursive: true }))
  const file = join(root, 'client.json')
  const exited = Promise.withResolvers()
  const { post } = await setup(t, {}, {
    desktop: {
      file: process.execPath,
      args: ['-e', "require('node:fs').writeFileSync('client.json', JSON.stringify(process.env))"],
      cwd: root,
    },
    env: { ...process.env, PERI_NSH_MINI_URL: 'http://127.0.0.1:8080', PERI_SWARM_API_KEY: miniKey,
      OPENAI_API_KEY: miniKey, PGBOXDB_PASSWORD: miniKey },
    onDesktopExit: exited.resolve,
  })
  await status(post('desktop'), 200)
  assert.equal(await exited.promise, 0)
  const result = await readFile(file, 'utf8')
  assert.ok(!result.includes(miniKey))
  assert.ok(!result.includes('PERI_NSH_MINI_URL'))
})

test('a real bridge uses only the configured gateway and canonical workspace on behalf of both clients', async (t) => {
  const requests = []
  const env = await miniServer(t, (req, res) => {
    requests.push([req.url, req.headers.authorization])
    res.setHeader('x-peri-swarm-contract', '1')
    res.setHeader('Content-Type', 'application/json')
    res.end(JSON.stringify({ status: 'ok', data: [], has_more: false }))
  })
  const bridge = await startBridge({ port: 0, env })
  t.after(() => bridge.close())
  const call = async (name, body, headers) => fetch(bridge.origin + '/api/' + name, {
    method: 'POST', headers: { ...content, ...headers }, body: JSON.stringify(body),
  })
  const web = { Origin: bridge.origin, 'X-Peri-Client': 'nsh-1', Authorization: 'Bearer ' + bridge.pairingCode }
  const native = { Authorization: 'Bearer ' + bridge.pairingCode }
  const info = await status(call('info', {}, web), 200)
  assert.equal(info.miniMode, 'external')
  assert.ok(!JSON.stringify(info).includes(miniKey))
  assert.ok(!JSON.stringify(info).includes(env.PERI_NSH_MINI_URL))
  for (const headers of [web, native]) {
    headers['X-Peri-Instance'] = info.instanceId
    assert.deepEqual(await status(call('list', {}, headers), 200), { sessions: [], dotSessionId: '' })
    await status(call('load', { sessionId: 'outside' }, headers), 409)
  }
  assert.equal(requests.length, 4)
  const query = new URL(requests[2][0], env.PERI_NSH_MINI_URL).searchParams
  assert.match(query.get('metadata[nsh_workspace]'), /^[a-f0-9]{64}$/)
  assert.equal(requests[2][1], 'Bearer ' + miniKey)
  assert.deepEqual(requests[2], requests[3])
  await bridge.close()
  assert.ok((await fetch(env.PERI_NSH_MINI_URL + '/healthz')).ok)
})

test('the direct Mini connection preserves SSE streaming and aborts the upstream request', { timeout: 5000 }, async (t) => {
  const closed = Promise.withResolvers()
  const env = await miniServer(t, (req, res) => {
    res.setHeader('x-peri-swarm-contract', '1')
    if (req.url === '/stream') {
      res.once('close', closed.resolve)
      res.writeHead(200, { 'Content-Type': 'text/event-stream' })
      res.write('data: {"text":"开始"}\n\n')
    } else {
      res.end('{"status":"ok"}')
    }
  })
  const connection = await connectMini({ env })
  const controller = new AbortController()
  const stream = await connection.fetch(connection.baseUrl + '/stream', { signal: controller.signal })
  const reader = stream.body.getReader()
  assert.equal(new TextDecoder().decode((await reader.read()).value), 'data: {"text":"开始"}\n\n')
  controller.abort()
  await assert.rejects(reader.read())
  await closed.promise
})

test('source and packaged desktop entries close the bridge with their trusted runner', {
  skip: process.platform === 'win32', timeout: 30_000,
}, async (t) => {
  const env = await miniServer(t, (req, res) => {
    res.setHeader('x-peri-swarm-contract', '1')
    res.end('{"status":"ok"}')
  })
  const root = await mkdtemp(join(tmpdir(), 'nsh-launch-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  // Exercise a symlinked temp path even on systems where /var is a real directory.
  const client = join(root, 'client')
  await mkdir(join(root, 'source'))
  await symlink('source', client, 'dir')
  const launcher = join(client, 'scripts/desktop.mjs')
  await cp(new URL('../bridge', import.meta.url), join(client, 'bridge'), { recursive: true })
  await cp(new URL('../scripts/desktop.mjs', import.meta.url), launcher)
  const marker = join(root, 'launched')
  const script = '#!' + process.execPath + '\n' + [
    "if (process.env.PERI_SWARM_API_KEY || process.env.PERI_NSH_MINI_URL) process.exit(5)",
    "if (process.argv[2] === '--version') console.log(process.env.NSH_TEST_VERSION || 'nsh 0.9.0 (test)')",
    "else require('node:fs').writeFileSync(process.env.MARKER, JSON.stringify([process.cwd(), process.argv.slice(2)]))",
    "if (process.argv[2] === 'run' && process.env.NSH_TEST_STOP) process.kill(process.pid, 'SIGTERM')",
  ].join('\n')
  const arm = join(root, 'arm.mjs')
  await writeFile(arm, "Object.defineProperty(process, 'arch', { value: 'arm64' })")
  async function launch(args, { arm64 = false, version, stop, error } = {}) {
    await rm(marker, { force: true })
    const flags = arm64 ? ['--import', arm] : []
    const cli = spawn(process.execPath, [...flags, launcher, '--port', '0'], {
      cwd: root, stdio: ['ignore', 'pipe', 'pipe'],
      env: { ...env, HOME: root, PATH: root, MARKER: marker, NSH_TEST_VERSION: version, NSH_TEST_STOP: stop },
    })
    t.after(() => { if (cli.exitCode === null) cli.kill() })
    let output = ''
    for (const stream of [cli.stdout, cli.stderr]) stream.on('data', (chunk) => { output += chunk })
    const [code] = await once(cli, 'close')
    assert.equal(code, error ? 1 : 0, output)
    assert.ok(!output.includes(miniKey))
    if (error) assert.match(output, error)
    if (!args) {
      await assert.rejects(readFile(marker), { code: 'ENOENT' })
      return
    }
    assert.deepEqual(JSON.parse(await readFile(marker, 'utf8')), [await realpath(client), args])
    const origin = output.match(/http:\/\/127\.0\.0\.1:\d+/)?.[0]
    assert.ok(origin)
    await assert.rejects(fetch(origin))
  }
  await writeFile(join(root, 'nsh'), script, { mode: 0o700 })
  await launch(['run'])
  await launch(null, { version: 'nsh 0.9.0-rc.1', error: /需要 NSH 0\.9\.0/ })
  await launch(['run'], { version: 'nsh 0.9.0', stop: '1', error: /桌面应用未正常退出.*SIGTERM/ })
  if (process.platform === 'linux' && process.arch === 'x64') {
    await launch(['run'], { arm64: true })
    await mkdir(join(client, 'desktop/linux-x64'), { recursive: true })
    await launch(null, { arm64: true, error: /没有此系统的桌面预构建/ })
    await writeFile(join(client, 'desktop/linux-x64/Peri'), script, { mode: 0o700 })
    await launch([])
  }
})
