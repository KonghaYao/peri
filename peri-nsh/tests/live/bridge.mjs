import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { join } from 'node:path'
import test from 'node:test'
import { startBridge } from '../../bridge/server.mjs'
import { createTransport } from '../../bridge/transport.mjs'
import { installFixturePlugin, isolatedPeri, requestTestWrite } from './provider.mjs'

const timeout = 25_000

async function setup(t, answer) {
  const fixture = await isolatedPeri(process.env.PERI_NSH_TEST_BIN, answer)
  let bridge
  t.after(async () => {
    try {
      await bridge?.close()
    } finally {
      await fixture.close()
    }
  })
  const { cwd } = fixture.options
  bridge = await startBridge({ port: 0, cwd, transport: createTransport(fixture.options) })
  let instanceId
  async function post(path, body, desktop = false, expected = 200) {
    const headers = desktop ? { Authorization: 'Bearer ' + bridge.pairingCode } : { Origin: bridge.origin }
    headers['X-Peri-Client'] = 'nsh-1'
    if (instanceId) headers['X-Peri-Instance'] = instanceId
    const response = await fetch(bridge.origin + '/api/' + path, {
      method: 'POST',
      headers: { ...headers, 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(12_000),
    })
    if (response.status !== expected) assert.fail(`${path} ${response.status} ${await response.text()}`)
    if (path !== 'send') return response.json()
    assert.match(response.headers.get('content-type'), /application\/x-ndjson/)
    return response
  }
  const info = await post('info', {})
  assert.equal(info.cwd, cwd)
  assert.ok(info.instanceId)
  instanceId = info.instanceId
  return { post, cwd, fixture }
}

async function readEvents(response, handle) {
  const events = []
  let pending = ''
  for await (const chunk of response.body.pipeThrough(new TextDecoderStream('utf-8', { fatal: true }))) {
    const lines = (pending + chunk).split('\n')
    pending = lines.pop()
    for (const line of lines) {
      const event = JSON.parse(line)
      events.push(event)
      await handle?.(event)
    }
  }
  assert.equal(pending, '', 'stream ended with a truncated frame')
  assert.equal(events.filter((e) => ['done', 'error'].includes(e.type)).length, 1)
  return events
}

test(
  'HTTP → ACP · browser rejects a tool call, paired desktop can read the resulting conversation',
  { timeout },
  async (t) => {
    let step = 0
    const { post, cwd } = await setup(t, () => (step++ === 0 ? requestTestWrite : ['没有', '写入文件。']))
    const { sessionId } = await post('prepare', {})
    const turnId = 'test-reject'
    const response = await post('send', { turnId, sessionId, text: '请求写入测试文件' })
    const events = await readEvents(response, async (event) => {
      if (event.type !== 'permission') return
      assert.equal(event.input.file_path, 'test-write.txt')
      const reject = event.options.find((o) => o.kind === 'reject_once')
      assert.ok(reject)
      const result = await post('permission', { turnId, requestId: event.requestId, optionId: reject.id })
      assert.equal(result.ok, true)
    })
    assert.equal(events.filter((e) => e.type === 'permission').length, 1)
    assert.equal(events.at(-1).type, 'done')
    assert.equal(events.at(-1).text, '没有写入文件。')
    assert.equal(events.at(-1).sessionId, sessionId)
    await assert.rejects(readFile(join(cwd, 'test-write.txt')), { code: 'ENOENT' })
    const list = await post('list', {}, true)
    assert.ok(list.sessions.some((s) => s.sessionId === sessionId))
    const loaded = await post('load', { sessionId }, true)
    assert.equal(loaded.messages.at(-1).text, events.at(-1).text)
  },
)

test(
  'HTTP → ACP · stop closes a live provider stream and the next prompt succeeds',
  { timeout },
  async (t) => {
    const started = Promise.withResolvers()
    const disconnected = Promise.withResolvers()
    let step = 0
    const { post } = await setup(t, (_, res) => {
      if (step++ > 0) return ['继续成功。']
      res.once('close', disconnected.resolve)
      started.resolve()
      return null
    })
    const turnId = 'test-stop'
    const { sessionId } = await post('prepare', {}, true)
    const response = await post('send', { turnId, sessionId, text: '暂停' }, true)
    await Promise.race([started.promise, waitForTimeout()])
    assert.equal((await post('cancel', { turnId }, true)).ok, true)
    const events = await readEvents(response)
    assert.equal(events.at(-1).code, 'cancelled')
    await Promise.race([disconnected.promise, waitForTimeout()])
    const continued = await post('send', { turnId: 'test-continue', sessionId, text: '继续' })
    const final = (await readEvents(continued)).at(-1)
    assert.equal(final.type, 'done')
    assert.equal(final.text, '继续成功。')
    assert.equal(final.sessionId, sessionId)
  },
)

test(
  'HTTP → ACP · read-only history, explicit branch approval and immutable source',
  { timeout },
  async (t) => {
    const seen = []
    const { post } = await setup(t, (request) => {
      seen.push(request)
      return [seen.length === 1 ? '原话题。' : '继续讨论。']
    })
    const { sessionId } = await post('prepare', {})
    const start = await readEvents(await post('send', { turnId: 'a', sessionId, text: '第一个话题' }))
    assert.equal(start.at(-1).text, '原话题。')
    const other = await post('prepare', {}, true)
    const read = await post('load', { sessionId })
    assert.equal(read.attached, false)
    assert.equal(read.messages.at(-1).text, '原话题。')
    const rejected = await post('prepare', { sessionId }, false, 409)
    assert.equal(rejected.code, 'PERI_FORK_REQUIRED')
    const blocked = await readEvents(await post('send', { turnId: 'b', sessionId, text: '继续' }, true))
    assert.equal(blocked.at(-1).code, 'PERI_FORK_REQUIRED')
    assert.equal((await post('load', { sessionId: other.sessionId })).attached, true)
    assert.equal(seen.length, 1)
    const fork = await post('prepare', { sessionId, allowFork: true })
    assert.equal(fork.forkedFrom, sessionId)
    assert.notEqual(fork.sessionId, sessionId)
    const result = await readEvents(
      await post('send', { turnId: 'c', sessionId: fork.sessionId, text: '继续' }),
    )
    assert.equal(result.at(-1).text, '继续讨论。')
    assert.equal(seen.length, 2)
    assert.ok(
      seen[1].messages.some(
        (message) => message.role === 'assistant' && JSON.stringify(message).includes('原话题。'),
      ),
    )
    assert.deepEqual((await post('load', { sessionId })).messages, read.messages)
  },
)

test(
  'HTTP → ACP · plugin settings require the active session and stay separate from turn selection',
  { timeout },
  async (t) => {
    const { post, fixture } = await setup(t)
    const { id, settings } = await installFixturePlugin(fixture)
    const original = await readFile(settings, 'utf8')
    const savedEnabled = async () => {
      const { enabledPlugins } = JSON.parse(await readFile(settings, 'utf8'))
      return Array.isArray(enabledPlugins) ? enabledPlugins.includes(id) : Boolean(enabledPlugins[id])
    }
    const stale = await post('prepare', {})
    const { sessionId } = await post('prepare', {}, true)
    const setting = { id, scope: 'user', enabled: false }
    const change = { sessionId, ...setting }
    const initial = [
      {
        id,
        name: 'sample',
        description: '',
        version: '1.0.0',
        scope: 'user',
        enabled: true,
        nextEnabled: true,
        toggleSupported: true,
      },
    ]
    assert.deepEqual(await post('installations', { sessionId }), initial)
    const oldList = await post('installations', { sessionId: stale.sessionId }, true, 409)
    assert.equal(oldList.code, 'PERI_SESSION')
    const oldChange = await post('configurePlugin', { sessionId: stale.sessionId, ...setting }, false, 409)
    assert.equal(oldChange.code, 'PERI_SESSION')
    await post('configurePlugin', { ...change, scope: 'project' }, true, 409)
    await post('configurePlugin', { ...change, id: 'missing@market' }, false, 409)
    assert.equal(await readFile(settings, 'utf8'), original)
    assert.deepEqual(await post('configurePlugin', change), setting)
    assert.equal(await savedEnabled(), false)
    const [pending] = await post('installations', { sessionId }, true)
    assert.deepEqual(pending, { ...initial[0], nextEnabled: false })
    assert.equal((await post('plugins', { sessionId }))[0].enabled, true)
    assert.equal(fixture.calls.length, 0)
    assert.deepEqual(await post('configurePlugin', { ...change, enabled: true }, true), {
      ...setting,
      enabled: true,
    })
    assert.equal(await savedEnabled(), true)
    assert.deepEqual(await post('installations', { sessionId }), initial)
  },
)

function waitForTimeout() {
  return new Promise((_, reject) => {
    setTimeout(() => reject(new Error('Timed out waiting for the local provider')), 5_000).unref()
  })
}
