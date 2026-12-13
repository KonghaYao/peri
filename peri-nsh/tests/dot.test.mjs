import assert from 'node:assert/strict'
import { mkdir, mkdtemp, readFile, realpath, rm, stat, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { startBridge } from '../bridge/server.mjs'

const scopeError = () => Object.assign(new Error('当前工作目录中没有此会话'), { code: 'PERI_SCOPE' })

async function workspace(t) {
  const root = await mkdtemp(join(tmpdir(), 'peri-nsh-dot-'))
  t.after(() => rm(root, { force: true, recursive: true }))
  const cwd = join(root, 'project')
  await mkdir(cwd)
  return { root, cwd: await realpath(cwd), file: join(root, 'config', 'workspaces.json') }
}

// A minimal ACP stand-in: dot resolves through restore (a trusted id) or
// prepare (a new session). New sessions are counted so a test can assert how
// often the host was asked to create one.
function host() {
  const state = { calls: [], created: 0 }
  const known = (id) => id === 'dot-1' || id === 'dot-2' || id === 'dot-new'
  return {
    state,
    transport: {
      async close() {},
      async prepare(id) {
        state.calls.push(id)
        if (id == null) {
          state.created++
          return { sessionId: 'dot-' + state.created }
        }
        // Saved ids are supposed to come through restore, not this scope check.
        throw scopeError()
      },
      async restore(id) {
        state.calls.push(id)
        if (!known(id)) throw scopeError()
        return { sessionId: id }
      },
      async load(id) {
        state.calls.push('load:' + id)
        return { sessionId: id, messages: [] }
      },
    },
  }
}

async function setup(t, { cwd, dotFile, transport }) {
  const bridge = await startBridge({ port: 0, cwd, dotFile, transport })
  t.after(() => bridge.close())
  const headers = {
    'Content-Type': 'application/json',
    Origin: bridge.origin,
    'X-Peri-Client': 'nsh-1',
  }
  const post = async (method, body = {}, expected = 200) => {
    const response = await fetch(bridge.origin + '/api/' + method, {
      method: 'POST',
      headers,
      body: JSON.stringify(body),
    })
    assert.equal(response.status, expected, method)
    return response.json()
  }
  const info = await post('info')
  assert.ok(info.instanceId)
  headers['X-Peri-Instance'] = info.instanceId
  return { bridge, post, info }
}

test('dot · first open persists one session and every reopen reuses it', async (t) => {
  const { cwd, file } = await workspace(t)
  const first = host()
  const a = await setup(t, { cwd, dotFile: file, transport: first.transport })
  assert.equal(a.info.dotSessionId, '')
  const created = await a.post('dot')
  assert.deepEqual(created, { sessionId: 'dot-1', recovered: false })
  assert.deepEqual(first.state.calls, [undefined])
  assert.equal(first.state.created, 1)

  const saved = JSON.parse(await readFile(file, 'utf8'))
  assert.deepEqual(saved, { version: 1, workspaces: { [cwd]: { dotSessionId: 'dot-1' } } })
  assert.equal((await stat(file)).mode & 0o777, 0o600)

  const again = await a.post('dot')
  assert.deepEqual(again, { sessionId: 'dot-1', recovered: false })
  assert.deepEqual(first.state.calls, [undefined, 'dot-1'])
  assert.equal(first.state.created, 1)

  // The saved id is trusted for prepare/load even though Peri's list is empty
  // until the first message.
  assert.equal((await a.post('prepare', { sessionId: 'dot-1' })).sessionId, 'dot-1')
  assert.deepEqual(await a.post('load', { sessionId: 'dot-1' }), { sessionId: 'dot-1', messages: [] })
  assert.deepEqual(first.state.calls.slice(-3), ['dot-1', 'dot-1', 'load:dot-1'])

  const second = host()
  const b = await setup(t, { cwd, dotFile: file, transport: second.transport })
  assert.equal(b.info.dotSessionId, 'dot-1')
  assert.deepEqual(await b.post('dot'), { sessionId: 'dot-1', recovered: false })
  assert.deepEqual(second.state.calls, ['dot-1'])
  assert.equal(second.state.created, 0)
  await a.post('dot', { cwd: '/' }, 400)
})

test('dot · two concurrent opens share one server-side creation', async (t) => {
  const { cwd, file } = await workspace(t)
  const state = { calls: [], created: 0 }
  const transport = {
    async close() {},
    async prepare(id) {
      state.calls.push(id)
      if (id == null) {
        state.created++
        await new Promise((resolve) => setTimeout(resolve, 60))
        return { sessionId: 'dot-' + state.created }
      }
      throw scopeError()
    },
    async restore(id) {
      state.calls.push(id)
      return { sessionId: id }
    },
  }
  const { post } = await setup(t, { cwd, dotFile: file, transport })
  const [one, two] = await Promise.all([post('dot'), post('dot')])
  assert.equal(one.sessionId, 'dot-1')
  assert.equal(two.sessionId, 'dot-1')
  assert.deepEqual(state.calls, [undefined])
  assert.equal(state.created, 1)
  const saved = JSON.parse(await readFile(file, 'utf8'))
  assert.deepEqual(saved.workspaces[cwd], { dotSessionId: 'dot-1' })
})

test('dot · an invalid saved session is replaced and the old id is only dropped locally', async (t) => {
  const { root, cwd, file } = await workspace(t)
  await mkdir(join(root, 'config'))
  await writeFile(file, JSON.stringify({ version: 1, workspaces: { [cwd]: { dotSessionId: 'gone' } } }))
  const state = { calls: [], created: 0 }
  const transport = {
    async close() {},
    async prepare(id) {
      state.calls.push(id)
      if (id == null) {
        state.created++
        return { sessionId: 'dot-new' }
      }
      throw scopeError()
    },
    async restore(id) {
      state.calls.push(id)
      if (id === 'gone') {
        throw Object.assign(new Error('session/load · session not found (NotApplied)'), {
          code: 'PERI_RPC',
          rpcCode: -32010,
        })
      }
      return { sessionId: id }
    },
  }
  const { post, info } = await setup(t, { cwd, dotFile: file, transport })
  assert.equal(info.dotSessionId, 'gone')
  const result = await post('dot')
  assert.deepEqual(result, { sessionId: 'dot-new', recovered: true })
  assert.deepEqual(state.calls, ['gone', undefined])
  const saved = JSON.parse(await readFile(file, 'utf8'))
  assert.deepEqual(saved, { version: 1, workspaces: { [cwd]: { dotSessionId: 'dot-new' } } })
  assert.equal(JSON.stringify(saved).includes('gone'), false)
})

test('dot · a broken config is reported and left byte-for-byte in place', async (t) => {
  const { root, cwd, file } = await workspace(t)
  await mkdir(join(root, 'config'))
  const broken = '{\n  "version": 1,\n  "workspaces": {'
  await writeFile(file, broken)
  const state = { calls: [] }
  const transport = {
    async close() {},
    async prepare(id) {
      state.calls.push(id)
      return { sessionId: 'dot-1' }
    },
  }
  const { post, info } = await setup(t, { cwd, dotFile: file, transport })
  // Info still works; only opening dot reports the damaged record.
  assert.equal(info.dotSessionId, '')
  const error = await post('dot', {}, 500)
  assert.match(error.error, /dot 配置文件不可用/)
  assert.match(error.error, /未做任何修改/)
  assert.ok(error.error.includes(file))
  assert.deepEqual(state.calls, [])
  assert.equal(await readFile(file, 'utf8'), broken)

  await writeFile(file, JSON.stringify({ version: 1, workspaces: { [cwd]: { dotSessionId: 42 } } }))
  const shape = await post('dot', {}, 500)
  assert.match(shape.error, /dotSessionId/)
  assert.deepEqual(state.calls, [])
})

test('dot · different working directories keep separate sessions in one config file', async (t) => {
  const root = await mkdtemp(join(tmpdir(), 'peri-nsh-dot-'))
  t.after(() => rm(root, { force: true, recursive: true }))
  const aDir = join(root, 'a')
  const bDir = join(root, 'b')
  await mkdir(aDir)
  await mkdir(bDir)
  const aCwd = await realpath(aDir)
  const bCwd = await realpath(bDir)
  const file = join(root, 'config', 'workspaces.json')
  const aHost = host()
  const bHost = host()
  const a = await setup(t, { cwd: aCwd, dotFile: file, transport: aHost.transport })
  const b = await setup(t, { cwd: bCwd, dotFile: file, transport: bHost.transport })
  const [left, right] = await Promise.all([a.post('dot'), b.post('dot')])
  assert.equal(left.sessionId, 'dot-1')
  assert.equal(right.sessionId, 'dot-1')
  const saved = JSON.parse(await readFile(file, 'utf8'))
  assert.deepEqual(saved.workspaces[aCwd], { dotSessionId: 'dot-1' })
  assert.deepEqual(saved.workspaces[bCwd], { dotSessionId: 'dot-1' })
  const next = host()
  const reopened = await setup(t, { cwd: aCwd, dotFile: file, transport: next.transport })
  assert.deepEqual(await reopened.post('dot'), { sessionId: 'dot-1', recovered: false })
  assert.equal(next.state.created, 0)
})

test('dot · only a missing session triggers replacement', async (t) => {
  const { root, cwd, file } = await workspace(t)
  await mkdir(join(root, 'config'))
  const original = JSON.stringify({ version: 1, workspaces: { [cwd]: { dotSessionId: 'saved' } } })
  await writeFile(file, original)
  const state = { calls: [] }
  const transport = {
    async close() {},
    async prepare() {
      throw new Error('prepare should not be used for a trusted id')
    },
    async restore(id) {
      state.calls.push(id)
      if (id === 'saved') throw Object.assign(new Error('Peri 未确认 Bypass 审批模式'), { code: 'PERI_MODE' })
      return { sessionId: 'unexpected' }
    },
  }
  const { post } = await setup(t, { cwd, dotFile: file, transport })
  const error = await post('dot', {}, 502)
  assert.match(error.error, /Bypass/)
  assert.deepEqual(state.calls, ['saved'])
  assert.equal(await readFile(file, 'utf8'), original)
})
