import { test } from 'node:test'
import assert from 'node:assert/strict'
import { mkdtemp, mkdir, rm, symlink, writeFile } from 'node:fs/promises'
import { request } from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { startBridge } from '../bridge/server.mjs'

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
  const headers = { ...content, Origin: origin, 'X-Peri-Client': 'nsh-1' }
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
  await status(post('cancel', []), 400)
  const prompt = { turnId: 'request1', text: 'Hello' }
  for (const bad of [
    { cwd: '/' },
    { command: 'other' },
    { model: 1 },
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
    async plugins(id) {
      return [{ id: id || 'test' }]
    },
  })
  assert.deepEqual(await status(post('list', { cursor: 'b' }), 200), { sessions: [], nextCursor: 'b' })
  assert.deepEqual(await status(post('prepare'), 200), { sessionId: 'new' })
  assert.deepEqual(await status(post('load', { sessionId: 'c' }), 200), { sessionId: 'c', messages: [] })
  assert.deepEqual(await status(post('plugins'), 200), [{ id: 'test' }])
  assert.deepEqual(await status(post('plugins', { sessionId: 'one' }), 200), [{ id: 'one' }])
  await status(post('plugins', { sessionId: '' }), 400)
})

test('MCP directory is read-only, needs an open session and never logs the URL', async (t) => {
  const secret = 'https://user:secret@example.test/mcp?token=TOPSECRET'
  const logs = []
  const log = console.log,
    errorLog = console.error
  console.log = (...args) => logs.push(args.join(' '))
  console.error = (...args) => logs.push(args.join(' '))
  t.after(() => {
    console.log = log
    console.error = errorLog
  })
  const calls = []
  const { post } = await setup(t, {
    async mcp(sessionId) {
      calls.push(sessionId)
      return {
        servers: [
          {
            name: 'docs',
            transport: 'http',
            connectionStatus: 'connected',
            oauthStatus: 'none',
            toolsCount: 0,
            tools: [],
            resourcesCount: 0,
            resources: [],
            subscriptions: null,
            version: null,
            connectedAt: null,
            protocolVersion: null,
            errorSummary: null,
            url: secret,
            registry: null,
            control: { restart: true, stop: true, unavailableReason: null },
          },
        ],
      }
    },
  })
  const directory = await status(post('mcp', { sessionId: 'session' }), 200)
  assert.equal(directory.servers[0].url, secret)
  assert.deepEqual(calls, ['session'])
  const missing = await status(post('mcp'), 409)
  assert.equal(missing.code, 'PERI_SESSION')
  assert.match(missing.error, /请先准备会话/)
  assert.equal(missing.error.includes(secret), false)
  await status(post('mcp', { sessionId: '' }), 400)
  await status(post('mcp', { cwd: '/' }), 400)
  assert.equal(logs.join(' ').includes(secret), false)
})

test('MCP maps a closed host session to a recoverable conflict without the URL', async (t) => {
  const { post } = await setup(t, {
    async mcp() {
      throw Object.assign(new Error('mcp/list · session not found'), {
        code: 'PERI_RPC',
        rpcCode: -32001,
      })
    },
  })
  const result = await status(post('mcp', { sessionId: 'closed' }), 409)
  assert.equal(result.code, 'PERI_SESSION')
  assert.match(result.error, /该会话尚未在 Peri 中打开/)
  assert.equal(result.error.includes('https://'), false)
})

test('plugin management requires the exact session, installation, scope and boolean target', async (t) => {  const calls = []
  const { post, headers } = await setup(t, {
    async installations(sessionId) {
      calls.push(sessionId)
      return [{ id: 'example', scope: 'local' }]
    },
    async setPlugin({ sessionId, ...setting }) {
      calls.push({ sessionId, ...setting })
      return setting
    },
  })
  const setting = { sessionId: 'session', id: 'example', scope: 'local', enabled: false }
  for (const invalid of [{}, { sessionId: '' }, { sessionId: 'session', scope: 'local' }]) {
    await status(post('installations', invalid), 400)
  }
  for (const invalid of [
    { sessionId: undefined },
    { sessionId: null },
    { id: undefined },
    { id: '' },
    { id: ['example'] },
    { scope: undefined },
    { scope: null },
    { scope: 'global' },
    { scope: 'User' },
    { scope: ['user'] },
    { enabled: undefined },
    { enabled: 'false' },
    { enabled: 1 },
    { cwd: 'workspace' },
  ])
    await status(post('configurePlugin', { ...setting, ...invalid }), 400)
  await status(post('configurePlugin', setting, { headers: content }), 401)
  await status(post('configurePlugin', setting, { headers: { ...headers, 'X-Peri-Instance': 'stale' } }), 409)
  assert.deepEqual(calls, [])
  assert.deepEqual(await status(post('installations', { sessionId: 'session' }), 200), [
    { id: 'example', scope: 'local' },
  ])
  assert.deepEqual(await status(post('configurePlugin', setting), 200), {
    id: 'example',
    scope: 'local',
    enabled: false,
  })
  assert.deepEqual(calls, ['session', setting])
})

test('a plugin change holds the exclusive slot until the host replies', { timeout: 5000 }, async (t) => {
  const started = Promise.withResolvers()
  const finish = Promise.withResolvers()
  const setting = { id: 'example', scope: 'project', enabled: true }
  const { post } = await setup(t, {
    async setPlugin() {
      started.resolve()
      await finish.promise
      return setting
    },
    async installations() {
      return []
    },
  })
  const body = { sessionId: 's', ...setting }
  const mutation = post('configurePlugin', body)
  await started.promise
  try {
    await status(post('configurePlugin', body), 409)
    await status(post('installations', { sessionId: 's' }), 409)
    await status(post('prepare'), 409)
    await status(post('send', { turnId: 'x', text: 'hello' }), 409)
    await status(post('info'), 200)
  } finally {
    finish.resolve()
  }
  assert.deepEqual(await status(mutation, 200), setting)
  await status(post('installations', { sessionId: 's' }), 200)
})

test('stream sends incremental updates, approves once and deduplicates completed turns', async (t) => {
  let calls = 0
  let choice
  const { post } = await setup(t, {
    async send({ onEvent, onPermission, signal, ...prompt }) {
      calls++
      assert.deepEqual(prompt, { text: 'hello', images: [{ mimeType: 'image/png', data: 'YQ==' }] })
      onEvent({ type: 'session', sessionId: 's' })
      choice = await onPermission({
        signal,
        title: '读取文件',
        input: { file: 'notes' },
        options: [{ id: 'allow_once' }],
      })
      onEvent({ type: 'delta', text: '内容\n第二行' })
      return { sessionId: 's', text: '内容\n第二行', stopReason: 'end_turn' }
    },
  })
  const body = { turnId: 'a', text: 'hello', images: [{ mimeType: 'image/png', data: 'YQ==' }] }
  const stream = frames(await post('send', body))
  assert.deepEqual((await stream.next()).value, { type: 'session', sessionId: 's' })
  const ask = (await stream.next()).value
  assert.equal(ask.type, 'permission')
  assert.equal(ask.input.file, 'notes')
  await status(post('send', body), 409)
  await status(post('list'), 409)
  await status(post('prepare'), 409)
  await status(post('installations', { sessionId: 's' }), 409)
  await status(post('configurePlugin', { sessionId: 's', id: 'example', scope: 'user', enabled: false }), 409)
  await status(post('cancel', { turnId: 'wrong' }), 409)
  const reply = { turnId: 'a', requestId: ask.requestId, optionId: 'allow_once' }
  await status(post('permission', { ...reply, optionId: 'invalid' }), 400)
  await status(post('permission', { ...reply, requestId: 'wrong' }), 409)
  await status(post('permission', reply), 200)
  await status(post('permission', reply), 409)
  assert.equal(choice, 'allow_once')
  assert.deepEqual((await stream.next()).value, { type: 'delta', text: '内容\n第二行' })
  assert.deepEqual((await stream.next()).value, {
    type: 'done',
    sessionId: 's',
    text: '内容\n第二行',
    stopReason: 'end_turn',
  })
  assert.ok((await stream.next()).done)
  await status(post('send', body), 409)
  assert.equal(calls, 1)
})

test('cancel and permission expiry both dismiss a pending request', async (t) => {
  const deadline = new AbortController()
  const decisions = []
  const { post } = await setup(t, {
    async send({ onPermission }) {
      decisions.push(await onPermission({ title: '测试', options: [], signal: deadline.signal }))
      return { sessionId: 's', text: 'finished', stopReason: 'end_turn' }
    },
  })
  for (const turnId of ['cancel', 'expire']) {
    const stream = frames(await post('send', { turnId, text: 'go' }))
    const ask = (await stream.next()).value
    assert.equal(ask.type, 'permission')
    if (turnId === 'cancel') {
      await status(post('cancel', { turnId }), 200)
      assert.equal((await stream.next()).value.code, 'cancelled')
    } else {
      deadline.abort(new DOMException('expired', 'TimeoutError'))
      assert.equal((await stream.next()).value.requestId, ask.requestId)
      assert.equal((await stream.next()).value.type, 'done')
    }
    assert.ok((await stream.next()).done)
    await status(post('permission', { turnId, requestId: ask.requestId, optionId: null }), 409)
  }
  assert.deepEqual(decisions, [null, null])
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
  const res = await post('send', { turnId: 'disconnect', text: 'first' })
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
  const stream = frames(await post('send', { turnId: 'e', text: 'test' }))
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
  const stream = frames(await post('send', { turnId: 'slow', text: 'first' }))
  let terminal
  for await (const event of stream) terminal = event
  assert.ok(attempts < 256)
  assert.equal(terminal.type, 'error')
  assert.match(terminal.error, /读取过慢/)
  await status(post('list'), 200)
})

test('shutdown aborts pending approvals and closes the HTTP listener', { timeout: 5000 }, async (t) => {
  const decision = Promise.withResolvers()
  const { post, close, origin } = await setup(t, {
    async send({ onPermission }) {
      const result = await onPermission({ title: 'test', options: [{ id: 'allow_once' }] })
      decision.resolve(result)
      return { sessionId: 's', text: '', stopReason: 'end_turn' }
    },
  })
  const response = await post('send', { turnId: 'shutdown', text: 'go' })
  const reader = response.body.getReader()
  await reader.read()
  await close()
  assert.equal(await decision.promise, null)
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
  const stale = { ...client, 'X-Peri-Instance': prior.instanceId }
  const current = await status(next.post('info', {}, { headers: stale }), 200)
  assert.notEqual(current.instanceId, prior.instanceId)
  assert.notEqual(current.cwd, prior.cwd)
  for (const path of ['list', 'load', 'send', 'prepare', 'plugins', 'mcp', 'cancel', 'permission', 'desktop']) {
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

test('only choices offered for the current approval are accepted, once', async (t) => {
  const decisions = []
  const app = await setup(t, {
    async send({ signal, onPermission }) {
      const options = [{ id: 'reject_once' }]
      const first = onPermission({ title: 'A', options, signal })
      options.push({ id: 'allow_once' })
      decisions.push(await first)
      decisions.push(await onPermission({ title: 'B', options, signal }))
      return { sessionId: 's', text: '', stopReason: 'end_turn' }
    },
  })
  const { instanceId } = await status(app.post('info'), 200)
  const headers = { ...app.headers, 'X-Peri-Client': 'nsh-1', 'X-Peri-Instance': instanceId }
  const turnId = 'decisions'
  const stream = frames(await app.post('send', { turnId, text: 'test' }, { headers }))
  const ask = (await stream.next()).value
  const reply = { turnId, requestId: ask.requestId, optionId: 'allow_once' }
  await status(app.post('permission', reply, { headers }), 400)
  await status(app.post('permission', { ...reply, optionId: null }, { headers }), 200)
  const next = (await stream.next()).value
  assert.notEqual(next.requestId, ask.requestId)
  await status(app.post('permission', reply, { headers }), 409)
  const valid = { ...reply, requestId: next.requestId }
  const stale = { ...headers, 'X-Peri-Instance': 'previous' }
  await status(app.post('permission', valid, { headers: stale }), 409)
  const replies = await Promise.all([0, 1].map(() => app.post('permission', valid, { headers })))
  assert.deepEqual(replies.map((r) => r.status).sort(), [200, 409])
  for (const reply of replies) await reply.json()
  assert.equal((await stream.next()).value.type, 'done')
  assert.ok((await stream.next()).done)
  assert.deepEqual(decisions, [null, 'allow_once'])
})

test('a prompt upload reserves the ACP slot until its body is read', { timeout: 5000 }, async (t) => {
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
    pending.end(JSON.stringify({ turnId: 'upload', text: 'hello' }))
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

test('stale preparation and plugin context return recoverable conflicts', async (t) => {
  const stale = (code) => {
    throw Object.assign(new Error('会话已切换'), { code })
  }
  const { post } = await setup(t, {
    async prepare() {
      stale('PERI_SCOPE')
    },
    async plugins() {
      stale('PERI_SESSION')
    },
  })
  for (const [method, code] of [
    ['prepare', 'PERI_SCOPE'],
    ['plugins', 'PERI_SESSION'],
  ]) {
    const result = await status(post(method, { sessionId: 'stale' }), 409)
    assert.equal(result.code, code)
  }
})
