import assert from 'node:assert/strict'
import test from 'node:test'
import { createTransport } from '../bridge/transport.mjs'

// This child implements a deliberately strict, incomplete ACP peer. Production
// integration with a real Peri process is covered separately in tests/live.
async function peer() {
  const { createInterface } = await import('node:readline')
  const send = (body) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...body }) + '\n')
  const reply = (id, result) => send({ id, result })
  const update = (sessionId, text, sessionUpdate = 'agent_message_chunk') =>
    send({
      method: 'session/update',
      params: {
        sessionId,
        update: {
          sessionUpdate,
          content: { type: 'text', text },
          messageId: 'm',
        },
      },
    })
  const mode = process.env.SCENARIO
  const config = { mode: 'bypass', model: 'opus', thinking_effort: 'high' }
  const rows = [
    { sessionId: 'keep', cwd: process.cwd(), title: '已有标题' },
    { sessionId: 'foreign', cwd: '/unrelated' },
  ]
  let current, question, cleanupSent
  for await (const line of createInterface({ input: process.stdin })) {
    const { id, method, params, result, error } = JSON.parse(line)
    if (
      id === 'form' &&
      result?.action === 'cancel' &&
      result._meta?.['peri.elicitationUnanswered'] === 'non_interactive_client'
    ) {
      send({ id: 'unknown', method: 'future/unsupported', params: {} })
      continue
    }
    if (id === 'unknown' && error?.code === -32601) {
      reply(question, { stopReason: 'end_turn' })
      question = undefined
      continue
    }
    if (result) {
      if (!question && result.outcome?.outcome === 'cancelled') continue
      if (id !== question) throw new Error('wrong reverse id')
      const answer = result.outcome
      update(current, answer.optionId ?? answer.outcome)
      reply(question, { stopReason: 'end_turn' })
      question = undefined
      continue
    }
    switch (method) {
      case 'initialize': {
        const offered = params.clientCapabilities._meta
        const plugins =
          mode !== 'legacy' &&
          offered['peri.userInputQueue'] &&
          offered['peri.userInputQueue.pluginSelections']
        reply(id, {
          protocolVersion: 1,
          agentCapabilities: {
            loadSession: mode !== 'setup',
            promptCapabilities: { image: true },
            sessionCapabilities: { fork: {} },
            _meta: {
              'peri.userInputQueue':
                mode !== 'legacy' && mode !== 'orphan-plugin' && offered['peri.userInputQueue'],
              'peri.userInputQueue.pluginSelections': plugins,
              'peri.sessionWorkspaceV1': mode !== 'legacy' && offered['peri.sessionWorkspaceV1'],
            },
          },
        })
        break
      }
      case 'session/new':
      case 'session/fork':
        if (current) throw new Error('unexpected new')
        if (method === 'session/fork' && params.sessionId !== 'keep')
          throw new Error('unexpected fork source')
        if (mode === 'cleanup' && !cleanupSent) {
          cleanupSent = true
          current = 'cleanup-target'
          send({
            id,
            error: {
              message: 'cleanup requested',
              code: -32010,
              data: {
                reason: 'session_cleanup_incomplete',
                sessionId: current,
              },
            },
          })
          break
        }
        current = 'new' + rows.length
        rows.push({ sessionId: current, cwd: process.cwd() })
        reply(id, { sessionId: current })
        break
      case 'session/list':
        if (current && mode === 'exit') process.exit(3)
        if (params.cursor) reply(id, { sessions: rows })
        else reply(id, { sessions: [], nextCursor: 'next' })
        break
      case 'session/set_config_option':
        if (params.sessionId !== current) throw new Error('wrong session')
        if (mode !== 'bypass') config[params.configId] = params.value
        reply(id, {
          configOptions: Object.entries(config).map(([id, currentValue]) => ({
            id,
            currentValue,
            options: ['opus', 'sonnet', 'low', 'high', 'default'].map((value) => ({ value, name: value })),
          })),
        })
        break
      case 'peri/session_history': {
        const message = (role, content) => ({ version: 1, type: 'message', message: { role, content } })
        if (mode === 'pictures') {
          const image = { type: 'image', source: { type: 'base64', data: 'private' } }
          const link = { type: 'image', source: { type: 'url', url: 'https://example.test/private' } }
          reply(id, {
            sessionId: params.sessionId,
            cwd: process.cwd(),
            payloads: [
              message('user', [image, link]),
              message('assistant', [{ type: 'text', text: '收到' }]),
              message('user', [{ type: 'text', text: '看图' }, image, { type: 'text', text: '吗？' }]),
              message('tool', [image]),
              message('user', [{ type: 'tool_result', content: [image] }]),
            ],
          })
          break
        }
        reply(id, {
          sessionId: params.sessionId,
          cwd: mode === 'mismatch' ? '/other' : process.cwd(),
          payloads: [
            message('system', 'system secret'),
            message('user', '请求'),
            { version: 1, type: 'system_reminder', reminder: { body: 'hidden' } },
            message('tool', 'tool output'),
            message('assistant', [
              { type: 'text', text: '答' },
              { type: 'reasoning', text: 'hidden' },
              { type: 'tool_use', text: 'hidden' },
              { type: 'text', text: '案' },
            ]),
          ],
        })
        break
      }
      case 'session/close':
        if (params.sessionId !== current) throw new Error('wrong close')
        current = undefined
        config.mode = 'bypass'
        reply(id, {})
        break
      case 'plugin/list': {
        if (params.sessionId !== current || !current) throw new Error('plugin snapshot needs a session')
        const demo = {
          name: 'demo',
          marketplace: 'tools',
          enabled: true,
          install_scope: 'user',
          toggle_supported: true,
        }
        const plugins =
          mode === 'installations'
            ? [
                { ...demo, root: 'private', version: '1' },
                { ...demo, version: '2' },
                { ...demo, install_scope: 'project', description: '项目插件' },
                { ...demo, install_scope: 'local' },
                { ...demo, name: 'readonly', toggle_supported: false },
                { ...demo, name: 'other', install_scope: 'unrecognized' },
              ]
            : [demo]
        reply(id, { plugins, hooks: [{ command: 'private' }] })
        break
      }
      case 'plugin/toggle':
        if (params.sessionId !== current || !current || typeof params.enable !== 'boolean')
          throw new Error('wrong toggle')
        if (mode === 'installations') {
          if (params.pluginId !== 'demo@tools' || !['project', 'local'].includes(params.scope)) {
            throw new Error('unauthorized or ambiguous record')
          }
          reply(id, { success: params.scope === 'project' })
          break
        }
        reply(id, { success: params.pluginId === 'demo@tools' && params.scope === 'user' })
        break
      case 'session/prompt': {
        if (config.mode !== 'default' || params.sessionId !== current) throw new Error('unsafe prompt')
        const text = params.prompt[0].text
        if (text === 'corrupt') {
          process.stdout.write('DO_NOT_ECHO_THIS\n')
          break
        }
        if (text === 'tool') {
          question = id
          const update = { sessionUpdate: 'tool_call', title: 'Inspect', status: 'pending' }
          send({ method: 'session/update', params: { sessionId: current, update } })
          send({ id: 'form', method: 'elicitation/create', params: { sessionId: current } })
          break
        }
        if (text === 'children') {
          for (const [messageId, peri] of [
            ['one', {}],
            ['two', { childRun: {} }],
            ['three', { sourceAgentId: 'child' }],
            ['four', {}],
          ]) {
            send({
              method: 'session/update',
              params: {
                sessionId: current,
                _meta: { peri },
                update: {
                  sessionUpdate: 'agent_message_chunk',
                  messageId,
                  content: { type: 'text', text: messageId },
                },
              },
            })
          }
          reply(id, { stopReason: 'end_turn', _meta: { peri: { pendingTasks: 2 } } })
          break
        }
        if (text === 'permission' || text === 'stale') {
          question = id
          send({
            id,
            method: 'session/request_permission',
            params: {
              sessionId: text === 'stale' ? 'another' : current,
              _meta: { 'peri.mcp': { server: 'workspace', tool: 'write' } },
              toolCall: { toolCallId: 't', title: 'Write', rawInput: { path: 'demo' } },
              options: ['allow_once', 'reject_once', 'allow_always'].map((kind) => ({
                kind,
                optionId: kind,
                name: kind,
              })),
            },
          })
          break
        }
        update('foreign', 'never')
        update(current, 'private', 'agent_thought_chunk')
        if (text === 'error') {
          send({
            id,
            error: { code: -32017, message: 'blocked', data: { reason: 'recovery_execution_blocked' } },
          })
          break
        }
        if (text === 'payload') update(current, JSON.stringify(params))
        else {
          const frame = Buffer.from(
            JSON.stringify({
              jsonrpc: '2.0',
              method: 'session/update',
              params: {
                sessionId: current,
                update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: '你好' } },
              },
            }) + '\n',
          )
          const offset = frame.indexOf('你') + 1
          process.stdout.write(frame.subarray(0, offset))
          await new Promise((resolve) => setTimeout(resolve, 5))
          process.stdout.write(frame.subarray(offset))
        }
        reply(id, { stopReason: 'end_turn' })
        update(current, 'late')
        break
      }
      case 'session/cancel':
        if (id != null || params.sessionId !== current) throw new Error('cancel must be a notification')
        if (question) reply(question, { stopReason: 'cancelled' })
        question = undefined
        break
      default:
        throw new Error('unknown request')
    }
  }
}

function setup(t, scenario = '') {
  const client = createTransport({
    command: process.execPath,
    args: ['--input-type=module', '-e', '(' + peer.toString() + ')()'],
    env: { SCENARIO: scenario },
  })
  t.after(() => client.close())
  return client
}

test('ACP · fragmented UTF-8, late chunks, workspace and replay boundaries', async (t) => {
  const client = setup(t)
  const events = []
  const first = await client.send({ text: '测试', onEvent: (e) => events.push(e) })
  assert.equal(first.text, '你好')
  assert.equal(events.filter((e) => e.type === 'delta').length, 1)
  assert.equal((await client.list()).nextCursor, 'next')
  await assert.rejects(client.load('foreign'), { code: 'PERI_SCOPE' })
  const loaded = await client.load('keep')
  assert.deepEqual(loaded.messages, [
    { role: 'user', text: '请求' },
    { role: 'assistant', text: '答案' },
  ])
  assert.equal(loaded.attached, false)
  assert.equal((await client.load(first.sessionId)).attached, true)
  await assert.rejects(client.prepare('keep'), { code: 'PERI_FORK_REQUIRED' })
  await assert.rejects(client.send({ text: 'confirm', sessionId: 'keep' }), { code: 'PERI_FORK_REQUIRED' })
  assert.equal((await client.prepare(first.sessionId)).sessionId, first.sessionId)
  assert.equal((await client.send({ text: '再问', sessionId: first.sessionId })).text, '你好')
})

test('ACP · only explicit confirmation creates a fork, history never calls load or resume', async (t) => {
  const client = setup(t)
  await assert.rejects(client.prepare('keep', { allowFork: 'true' }), { code: 'PERI_INVALID' })
  await assert.rejects(client.prepare('foreign', { allowFork: true }), { code: 'PERI_SCOPE' })
  const prepared = await client.prepare('keep', { allowFork: true })
  assert.equal(prepared.forkedFrom, 'keep')
  assert.notEqual(prepared.sessionId, 'keep')
  const current = await client.send({ text: 'already here', sessionId: prepared.sessionId, allowFork: true })
  assert.equal(current.sessionId, prepared.sessionId)
  assert.equal(current.forkedFrom, undefined)
  const events = []
  const next = await client.send({
    text: 'reply',
    sessionId: 'keep',
    allowFork: true,
    onEvent: (event) => events.push(event),
  })
  assert.equal(next.forkedFrom, 'keep')
  assert.notEqual(next.sessionId, prepared.sessionId)
  assert.deepEqual(events[0], { type: 'session', sessionId: next.sessionId, forkedFrom: 'keep' })
  await assert.rejects(setup(t, 'mismatch').load('keep'), { code: 'PERI_SCOPE' })
  await assert.rejects(setup(t, 'legacy').load('keep'), { code: 'PERI_PROTOCOL' })
})

test('ACP · history distinguishes untitled sessions and preserves titles supplied by Peri', async (t) => {
  const client = setup(t)
  await client.prepare()
  await client.prepare()
  const { sessions } = await client.list({ cursor: 'next' })
  assert.deepEqual(
    sessions.map((item) => item.title),
    ['已有标题', '新聊天 · new2', '新聊天 · new3'],
  )
})

test('ACP · history exposes only the count of user images, including turns without text', async (t) => {
  const history = await setup(t, 'pictures').load('keep')
  assert.deepEqual(history.messages, [
    { role: 'user', text: '', files: ['图片 × 2'] },
    { role: 'assistant', text: '收到' },
    { role: 'user', text: '看图吗？', files: ['图片 × 1'] },
  ])
})

test('ACP · setup cleanup closes the reserved identity before the next request', async (t) => {
  const client = setup(t, 'cleanup')
  await assert.rejects(client.prepare(), { rpcCode: -32010, reason: 'session_cleanup_incomplete' })
  assert.equal((await client.prepare()).sessionId, 'new2')
})

test('ACP · child runs stay out of the parent response, pending task count is preserved', async (t) => {
  const client = setup(t)
  const events = []
  const done = await client.send({ text: 'children', onEvent: (event) => events.push(event) })
  assert.equal(done.pendingTasks, 2)
  assert.equal(done.text, 'one\n\nfour')
  assert.equal(
    events
      .filter((e) => e.type === 'delta')
      .map((e) => e.text)
      .join(''),
    done.text,
  )
})

test('ACP · options, images and per-turn plugin selections use host identities', async (t) => {
  const client = setup(t)
  await assert.rejects(client.plugins(), { code: 'PERI_SESSION' })
  const image = { mimeType: 'image/png', data: 'AQID' }
  const events = []
  const result = await client.send({
    text: 'payload',
    images: [image],
    model: 'sonnet',
    effort: 'low',
    pluginIds: ['demo@tools', 'demo@tools'],
    onEvent: (e) => events.push(e),
  })
  const options = events.find((e) => e.type === 'options')
  assert.equal(options.model, 'sonnet')
  assert.equal(options.effort, 'low')
  const params = JSON.parse(result.text)
  assert.deepEqual(params.prompt, [
    { type: 'text', text: 'payload' },
    { type: 'image', ...image },
  ])
  assert.deepEqual(params.pluginSelections, [{ pluginId: 'demo@tools' }])
  const plugin = { id: 'demo@tools', scope: 'user', enabled: false }
  await assert.rejects(client.setPlugin({ ...plugin, scope: 'local' }), { code: 'PERI_INVALID' })
  await client.setPlugin(plugin)
  const [snapshot] = await client.plugins()
  assert.equal(snapshot.enabled, true)
  assert.equal(snapshot.nextEnabled, false)
})

test('ACP · reject unsupported inputs before posting any prompt', async (t) => {
  const client = setup(t, 'legacy')
  await assert.rejects(client.send({ text: 'msg', pluginIds: ['demo@tools'] }), /插件/)
  await assert.rejects(
    client.send({ text: 'msg', images: [{ mimeType: 'text/plain', data: 'AAAA' }] }),
    /图片/,
  )
  await assert.rejects(client.send({ text: '' }), /消息为空/)
  await assert.rejects(client.send({ text: 'msg', model: 'invented' }), /模型/)
  await assert.rejects(client.send({ text: 'msg', effort: 'invented' }), /思考/)
})

test('ACP · plugin selection requires its parent queue capability and the expected session', async (t) => {
  const client = setup(t)
  const first = await client.prepare()
  const next = await client.prepare()
  await assert.rejects(client.plugins(first.sessionId), { code: 'PERI_SESSION' })
  assert.equal((await client.plugins(next.sessionId))[0].id, 'demo@tools')

  const legacy = setup(t, 'orphan-plugin')
  const { sessionId } = await legacy.prepare()
  await assert.rejects(legacy.plugins(sessionId), /不支持按回合选择插件/)
  await assert.rejects(
    legacy.send({ sessionId, text: 'payload', pluginIds: ['demo@tools'] }),
    /不支持按回合选择插件/,
  )
  assert.equal((await legacy.send({ sessionId, text: 'normal' })).text, '你好')
  assert.equal((await legacy.installations(sessionId))[0].toggleSupported, true)
})

test('ACP · installation management rejects stale, ambiguous and read-only records, with scoped pending state', async (t) => {
  const client = setup(t, 'installations')
  const first = await client.prepare()
  const { sessionId } = await client.prepare()
  const change = { sessionId, id: 'demo@tools', scope: 'project', enabled: false }
  await assert.rejects(client.installations(first.sessionId), { code: 'PERI_SESSION' })
  await assert.rejects(client.setPlugin({ ...change, sessionId: first.sessionId }), { code: 'PERI_SESSION' })
  const entries = await client.installations(sessionId)
  assert.deepEqual(
    entries.map((p) => p.toggleSupported),
    [false, false, true, true, false, false],
  )
  assert.deepEqual(entries[2], {
    id: 'demo@tools',
    name: 'demo',
    scope: 'project',
    description: '项目插件',
    version: '',
    enabled: true,
    nextEnabled: true,
    toggleSupported: true,
  })
  assert.equal(JSON.stringify(entries).includes('private'), false)
  for (const invalid of [
    { scope: 'user' },
    { scope: 'unrecognized', id: 'other@tools' },
    { scope: 'user', id: 'readonly@tools' },
    { scope: null },
    { id: 'unknown' },
    { enabled: 'false' },
  ])
    await assert.rejects(client.setPlugin({ ...change, ...invalid }), { code: 'PERI_INVALID' })
  await assert.rejects(client.setPlugin({ ...change, scope: 'local' }), { code: 'PERI_PROTOCOL' })
  assert.deepEqual(await client.installations(sessionId), entries)
  assert.deepEqual(await client.setPlugin(change), { id: 'demo@tools', scope: 'project', enabled: false })
  const updated = await client.installations(sessionId)
  assert.deepEqual(
    updated.map((p) => p.nextEnabled),
    [true, true, false, true, true, true],
  )
  assert.ok(updated.every((p) => p.enabled))
  assert.equal((await client.plugins(sessionId)).filter((p) => p.id === change.id).length, 1)
})

test('ACP · only active, explicitly chosen one-shot permissions are returned', async (t) => {
  const client = setup(t)
  for (const answer of ['allow_once', 'reject_once', 'allow_always', undefined]) {
    const result = await client.send({
      text: 'permission',
      onPermission:
        answer &&
        (async (p) => {
          assert.deepEqual(p.input, { path: 'demo' })
          assert.equal(p.title, 'Write · workspace / write')
          assert.deepEqual(
            p.options.map((row) => row.id),
            ['allow_once', 'reject_once'],
          )
          return answer
        }),
    })
    assert.equal(result.text, answer?.endsWith('_once') ? answer : 'cancelled')
  }
  const stale = await client.send({ text: 'stale', onPermission: () => assert.fail('wrong session') })
  assert.equal(stale.text, 'cancelled')
})

test('ACP · unsupported forms report status and unknown requests receive an explicit error', async (t) => {
  const client = setup(t)
  const events = []
  const turn = await client.send({ text: 'tool', onEvent: (event) => events.push(event) })
  assert.equal(turn.stopReason, 'end_turn')
  assert.deepEqual(
    events.filter((e) => e.type === 'status').map((e) => e.text),
    ['Inspect · pending', '暂不支持此工具表单，已取消'],
  )
})

test('ACP · cancellation expires pending approval and permits a subsequent turn', async (t) => {
  const client = setup(t)
  const started = Promise.withResolvers()
  const stop = new AbortController()
  const first = client.send({
    text: 'permission',
    signal: stop.signal,
    onPermission: (p) => {
      started.resolve(p.signal)
      return new Promise(() => {})
    },
  })
  const done = await started.promise
  await assert.rejects(client.list(), { code: 'PERI_BUSY' })
  stop.abort()
  await assert.rejects(first, { name: 'AbortError' })
  assert.equal(done.aborted, true)
  assert.equal((await client.send({ text: 'again' })).text, '你好')
  await Promise.all([client.close(), client.close()])
  await assert.rejects(client.prepare(), { code: 'PERI_CLOSED' })
})

test('ACP · abort before startup or before submission never dispatches a prompt', async (t) => {
  const absent = createTransport({ command: 'no-acp-executable', env: { PATH: '' } })
  await assert.rejects(absent.send({ text: 'hello', signal: AbortSignal.abort() }), { name: 'AbortError' })
  await absent.close()
  const client = setup(t)
  const stop = new AbortController()
  const emitted = []
  await assert.rejects(
    client.send({
      text: 'permission',
      signal: stop.signal,
      onEvent: (e) => {
        emitted.push(e.type)
        stop.abort()
      },
      onPermission: () => assert.fail('no prompt expected'),
    }),
    { name: 'AbortError' },
  )
  assert.deepEqual(emitted, ['session'])
  assert.equal((await client.send({ text: 'second' })).text, '你好')
})

test('ACP · shutdown cancels a pending permission and a dead child can be replaced', async (t) => {
  const client = setup(t, 'exit')
  await client.prepare()
  await assert.rejects(client.list(), { code: 'PERI_EXIT' })
  const asked = Promise.withResolvers()
  const answer = client.send({
    text: 'permission',
    onPermission: (p) => {
      asked.resolve(p.signal)
      return new Promise(() => {})
    },
  })
  const signal = await asked.promise
  await Promise.all([client.close(), assert.rejects(answer, { name: 'AbortError' })])
  assert.equal(signal.aborted, true)
})

test('ACP · errors surface clearly, no malformed output or implicit prompt retries', async (t) => {
  const client = setup(t)
  await assert.rejects(client.send({ text: 'error' }), {
    code: 'PERI_RPC',
    reason: 'recovery_execution_blocked',
  })
  await assert.rejects(
    client.send({ text: 'corrupt' }),
    (e) => e.code === 'PERI_PROTOCOL' && !e.message.includes('DO_NOT_ECHO_THIS'),
  )
  assert.equal((await client.send({ text: 'new process' })).text, '你好')
  await assert.rejects(setup(t, 'setup').prepare(), { code: 'PERI_SETUP' })
  await assert.rejects(setup(t, 'bypass').send({ text: 'must not run' }), { code: 'PERI_MODE' })
  const missing = createTransport({ command: 'peri-nsh-missing-acp-test-binary', env: { PATH: '' } })
  await assert.rejects(missing.list(), { code: 'ENOENT' })
  await missing.close()
})
