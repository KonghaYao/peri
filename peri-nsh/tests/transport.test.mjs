import assert from 'node:assert/strict'
import test from 'node:test'
import { createTransport } from '../bridge/transport.mjs'

function textValues(value, result = []) {
  if (typeof value === 'string') result.push(value)
  else if (Array.isArray(value)) for (const entry of value) textValues(entry, result)
  else if (value && typeof value === 'object') for (const entry of Object.values(value)) textValues(entry, result)
  return result
}

function hasLoneSurrogate(value) {
  for (const text of textValues(value)) {
    for (let index = 0; index < text.length; index++) {
      const code = text.charCodeAt(index)
      if (code >= 0xd800 && code <= 0xdbff) {
        const next = text.charCodeAt(index + 1)
        if (!(next >= 0xdc00 && next <= 0xdfff)) return true
        index++
      } else if (code >= 0xdc00 && code <= 0xdfff) return true
    }
  }
  return false
}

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
  const config = { mode: mode === 'no-bypass' ? 'default' : 'bypass', model: 'opus', thinking_effort: 'high' }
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
              'peri.mcpControlV1': mode !== 'legacy' && offered['peri.mcpControlV1'],
            },
          },
        })
        break
      }
      case 'session/new':
        if (current) throw new Error('unexpected new')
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
      case 'session/load':
        if (!rows.some((row) => row.sessionId === params.sessionId) || params.cwd !== process.cwd())
          throw new Error('unexpected load')
        // History replay must be ignored by the bridge; it reads
        // peri/session_history separately for the GUI.
        update(params.sessionId, 'replay-noise')
        current = params.sessionId
        reply(id, {})
        break
      case 'session/fork':
        throw new Error('unexpected fork')
      case 'session/list':
        if (current && mode === 'exit') process.exit(3)
        if (params.cursor) reply(id, { sessions: rows })
        else reply(id, { sessions: [], nextCursor: 'next' })
        break
      case 'session/set_config_option':
        if (params.configId !== 'mode' && params.sessionId !== current) throw new Error('wrong session')
        if (mode !== 'bypass' && mode !== 'no-bypass') config[params.configId] = params.value
        reply(id, {
          configOptions: Object.entries(config).map(([id, currentValue]) => ({
            id,
            currentValue,
            options: ['opus', 'sonnet', 'low', 'high', 'default'].map((value) => ({ value, name: value })),
          })),
        })
        break
      case 'peri/session_history': {
        const message = (role, content, extra = {}) => ({
          version: 1,
          type: 'message',
          message: { role, content, ...extra },
        })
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
            message('assistant', [
              { type: 'text', text: '答' },
              { type: 'reasoning', text: 'hidden' },
              { type: 'tool_use', id: 'call-1', name: 'Read', input: { file_path: '/tmp/a.rs' } },
              { type: 'tool_use', id: 'call-2', name: 'Write', input: { file_path: '/tmp/b.rs' } },
              { type: 'text', text: '案' },
            ]),
            message('tool', 'file body', {
              tool_call_id: 'call-1',
              is_error: false,
              execution: { status: 'completed', exit_code: 0, output_ref: 'out-1' },
            }),
            message('tool', 'denied', {
              tool_call_id: 'call-2',
              is_error: true,
              execution: { status: 'failed', exit_code: 1 },
            }),
          ],
        })
        break
      }
      case 'session/close':
        if (params.sessionId !== current) throw new Error('wrong close')
        current = undefined
        config.mode = mode === 'no-bypass' ? 'default' : 'bypass'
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
      case 'mcp/list': {
        if (!rows.some((row) => row.sessionId === params.sessionId)) {
          send({
            id,
            error: { code: -32001, message: 'session not found', data: { reason: 'session_not_found' } },
          })
          break
        }
        reply(id, {
          servers: [
            {
              name: 'docs',
              transport: 'http',
              connectionStatus: 'connected',
              oauthStatus: 'none',
              toolsCount: 1,
              tools: [{ name: 'search', description: 'docs' }],
              resourcesCount: 0,
              resources: [],
              subscriptions: null,
              version: '1.0.0',
              connectedAt: '2026-12-12T00:00:00Z',
              protocolVersion: '2026-07-28',
              errorSummary: null,
              url: 'https://user:secret@example.test/mcp?token=TOPSECRET',
              registry: null,
              control: { restart: true, stop: true, unavailableReason: null },
            },
          ],
        })
        break
      }
      case 'session/prompt': {
        if (config.mode !== 'bypass' || params.sessionId !== current) throw new Error('unsafe prompt')
        const text = params.prompt[0].text
        if (text === 'corrupt') {
          process.stdout.write('DO_NOT_ECHO_THIS\n')
          break
        }
        if (text === 'tool') {
          question = id
          const update = { sessionUpdate: 'tool_call', toolCallId: 'inspect', title: 'Inspect', status: 'pending' }
          send({ method: 'session/update', params: { sessionId: current, update } })
          send({ id: 'form', method: 'elicitation/create', params: { sessionId: current } })
          break
        }
        if (text === 'tools' || text === 'tool-long' || text === 'tool-long-cjk') {
          const long = text === 'tool-long-cjk' ? '汉'.repeat(16_384) : 'x'.repeat(40_000)
          send({
            method: 'session/update',
            params: {
              sessionId: current,
              update: {
                sessionUpdate: 'tool_call',
                toolCallId: 't1',
                title: 'Bash',
                name: 'Bash',
                kind: 'execute',
                status: 'in_progress',
                rawInput: { command: 'echo hi' },
              },
            },
          })
          // Progress updates must not reach the GUI.
          send({
            method: 'session/update',
            params: {
              sessionId: current,
              update: {
                sessionUpdate: 'tool_call_update',
                toolCallId: 't1',
                status: 'in_progress',
                content: [{ type: 'content', content: { type: 'text', text: 'partial' } }],
              },
            },
          })
          send({
            method: 'session/update',
            params: {
              sessionId: current,
              update: {
                sessionUpdate: 'tool_call_update',
                toolCallId: 't1',
                status: 'completed',
                content: [
                  {
                    type: 'content',
                    content: { type: 'text', text: text.startsWith('tool-long') ? long : 'hi' },
                  },
                  { type: 'content', content: { type: 'image', data: 'AAAA', mimeType: 'image/png' } },
                ],
                rawOutput: text.startsWith('tool-long') ? long : 'hi',
              },
            },
          })
          send({
            method: 'session/update',
            params: {
              sessionId: current,
              update: {
                sessionUpdate: 'tool_call',
                toolCallId: 't2',
                title: 'Edit',
                name: 'Edit',
                kind: 'edit',
                status: 'in_progress',
                rawInput: { file_path: '/tmp/a.ts', old_string: 'a\nb\n', new_string: 'a\nc\nd\n' },
              },
            },
          })
          send({
            method: 'session/update',
            params: {
              sessionId: current,
              update: {
                sessionUpdate: 'tool_call_update',
                toolCallId: 't2',
                status: 'completed',
                content: [{ type: 'diff', path: '/tmp/a.ts', oldText: 'a\nb\n', newText: 'a\nc\nd\n' }],
              },
            },
          })
          send({
            method: 'session/update',
            params: {
              sessionId: current,
              update: {
                sessionUpdate: 'tool_call',
                toolCallId: 't3',
                title: 'TodoWrite',
                name: 'TodoWrite',
                status: 'in_progress',
                rawInput: {
                  todos: [
                    { content: '检查', status: 'completed' },
                    { content: '修复', status: 'in_progress', activeForm: '修复中' },
                  ],
                },
              },
            },
          })
          send({
            method: 'session/update',
            params: {
              sessionId: current,
              update: {
                sessionUpdate: 'tool_call_update',
                toolCallId: 't3',
                status: 'completed',
                content: [{ type: 'content', content: { type: 'text', text: 'updated' } }],
              },
            },
          })
          update(current, text.startsWith('tool-long') ? '长输出完成' : '工具完成')
          reply(id, { stopReason: 'end_turn' })
          break
        }
        if (text === 'tool-input' || text === 'tool-input-ascii') {
          const rawInput =
            text === 'tool-input-ascii'
              ? { command: 'x'.repeat(2000), content: 'y'.repeat(2001) }
              : {
                  ...Object.fromEntries(
                    Array.from({ length: 8 }, (_, index) => [`ascii${index}`, 'x'.repeat(4000)]),
                  ),
                  emoji: '😀'.repeat(4000),
                  cjk: '汉'.repeat(4000),
                }
          send({
            method: 'session/update',
            params: {
              sessionId: current,
              update: {
                sessionUpdate: 'tool_call',
                toolCallId: 'input-1',
                title: 'Write',
                name: 'Write',
                status: 'in_progress',
                rawInput,
              },
            },
          })
          send({
            method: 'session/update',
            params: {
              sessionId: current,
              update: {
                sessionUpdate: 'tool_call_update',
                toolCallId: 'input-1',
                status: 'completed',
                content: [{ type: 'content', content: { type: 'text', text: 'ok' } }],
              },
            },
          })
          update(current, '输入完成')
          reply(id, { stopReason: 'end_turn' })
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
    {
      role: 'assistant',
      text: '答案',
      tools: [
        {
          id: 'call-1',
          name: 'Read',
          title: 'Read',
          kind: 'read',
          status: 'completed',
          rawInput: { file_path: '/tmp/a.rs' },
          inputTruncated: false,
          output: 'file body',
          outputTruncated: false,
          isError: false,
          images: 0,
          executionStatus: 'completed',
          exitCode: 0,
          outputRef: 'out-1',
        },
        {
          id: 'call-2',
          name: 'Write',
          title: 'Write',
          kind: 'edit',
          status: 'failed',
          rawInput: { file_path: '/tmp/b.rs' },
          inputTruncated: false,
          output: 'denied',
          outputTruncated: false,
          isError: true,
          images: 0,
          executionStatus: 'failed',
          exitCode: 1,
        },
      ],
    },
  ])
  assert.equal(loaded.attached, false)
  assert.equal((await client.load(first.sessionId)).attached, true)
  const restored = await client.prepare('keep')
  assert.equal(restored.sessionId, 'keep')
  const continued = await client.send({ text: '继续', sessionId: 'keep' })
  assert.equal(continued.sessionId, 'keep')
  assert.equal(continued.text, '你好')
  assert.equal((await client.prepare(first.sessionId)).sessionId, first.sessionId)
  assert.equal((await client.send({ text: '再问', sessionId: first.sessionId })).text, '你好')
})

test('ACP · detached history restores the same session without a fork', async (t) => {
  const client = setup(t)
  await assert.rejects(client.prepare('foreign'), { code: 'PERI_SCOPE' })
  const prepared = await client.prepare('keep')
  assert.equal(prepared.sessionId, 'keep')
  assert.equal(prepared.forkedFrom, undefined)
  const events = []
  const continued = await client.send({ text: '继续', sessionId: 'keep', onEvent: (event) => events.push(event) })
  assert.equal(continued.sessionId, 'keep')
  assert.equal(continued.text, '你好')
  assert.deepEqual(events[0], { type: 'session', sessionId: 'keep' })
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

test('ACP · MCP list requires an open session, advertises control and forwards the projection', async (t) => {
  const client = setup(t)
  // No session id is rejected before the host is asked: the bridge must not
  // create a session just to render the MCP page.
  await assert.rejects(client.mcp(), { code: 'PERI_SESSION' })
  await assert.rejects(client.mcp(), (error) => !error.message.includes('TOPSECRET'))
  const { sessionId } = await client.prepare()
  const { servers } = await client.mcp(sessionId)
  assert.equal(servers.length, 1)
  assert.deepEqual(servers[0], {
    name: 'docs',
    transport: 'http',
    connectionStatus: 'connected',
    oauthStatus: 'none',
    toolsCount: 1,
    tools: [{ name: 'search', description: 'docs' }],
    resourcesCount: 0,
    resources: [],
    subscriptions: null,
    version: '1.0.0',
    connectedAt: '2026-12-12T00:00:00Z',
    protocolVersion: '2026-07-28',
    errorSummary: null,
    url: 'https://user:secret@example.test/mcp?token=TOPSECRET',
    registry: null,
    control: { restart: true, stop: true, unavailableReason: null },
  })
  // The host's typed session error is preserved for the HTTP layer to map.
  await assert.rejects(client.mcp('missing'), {
    code: 'PERI_RPC',
    rpcCode: -32001,
    reason: 'session_not_found',
  })
  const legacy = setup(t, 'legacy')
  await legacy.prepare()
  await assert.rejects(legacy.mcp('keep'), /不支持 MCP 服务器列表/)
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
    ['暂不支持此工具表单，已取消'],
  )
  assert.deepEqual(
    events.filter((e) => e.type === 'tool').map((e) => ({
      phase: e.phase,
      id: e.id,
      name: e.name,
      kind: e.kind,
      status: e.status,
    })),
    [{ phase: 'start', id: 'inspect', name: 'Inspect', kind: 'other', status: 'pending' }],
  )
})

test('ACP · tool calls stream structured start and terminal frames', async (t) => {
  const client = setup(t)
  const events = []
  const result = await client.send({ text: 'tools', onEvent: (event) => events.push(event) })
  assert.equal(result.text, '工具完成')
  const tools = events.filter((event) => event.type === 'tool')
  assert.equal(tools.length, 6)
  const t1 = tools.filter((event) => event.id === 't1')
  assert.deepEqual(
    t1.map(({ phase, name, kind, status, rawInput, output, isError, images }) => ({
      phase,
      name,
      kind,
      status,
      rawInput,
      output,
      isError,
      images,
    })),
    [
      {
        phase: 'start',
        name: 'Bash',
        kind: 'execute',
        status: 'in_progress',
        rawInput: { command: 'echo hi' },
        output: undefined,
        isError: false,
        images: 0,
      },
      {
        phase: 'end',
        name: 'Bash',
        kind: 'execute',
        status: 'completed',
        rawInput: { command: 'echo hi' },
        output: 'hi',
        isError: false,
        images: 1,
      },
    ],
  )
  const edit = tools.find((event) => event.id === 't2' && event.phase === 'end')
  assert.deepEqual(edit.changes, [{ path: '/tmp/a.ts', oldLines: 3, newLines: 4, added: 2, removed: 1 }])
  const todo = tools.find((event) => event.id === 't3' && event.phase === 'start')
  assert.deepEqual(todo.todos, [
    { content: '检查', status: 'completed' },
    { content: '修复', status: 'in_progress', activeForm: '修复中' },
  ])
})

test('ACP · tool output is bounded before it reaches the client', async (t) => {
  const client = setup(t)
  const events = []
  await client.send({ text: 'tool-long', onEvent: (event) => events.push(event) })
  const end = events.find((event) => event.type === 'tool' && event.id === 't1' && event.phase === 'end')
  assert.equal(end.output.length, 16 * 1024)
  assert.equal(Buffer.byteLength(end.output, 'utf8'), 16 * 1024)
  assert.equal(end.outputTruncated, true)
})

test('ACP · CJK tool output is capped by UTF-8 bytes without splitting a character', async (t) => {
  const client = setup(t)
  const events = []
  await client.send({ text: 'tool-long-cjk', onEvent: (event) => events.push(event) })
  const end = events.find((event) => event.type === 'tool' && event.id === 't1' && event.phase === 'end')
  assert.ok(Buffer.byteLength(end.output, 'utf8') <= 16 * 1024)
  assert.ok(Buffer.byteLength(end.output, 'utf8') > 16 * 1024 - 3)
  assert.match(end.output, /^汉+$/)
  assert.equal(end.outputTruncated, true)
  assert.deepEqual(JSON.parse(JSON.stringify({ output: end.output })), { output: end.output })
})

test('ACP · CJK and emoji tool input is capped by UTF-8 bytes without splitting a character', async (t) => {
  const client = setup(t)
  const events = []
  await client.send({ text: 'tool-input', onEvent: (event) => events.push(event) })
  const start = events.find((event) => event.type === 'tool' && event.id === 'input-1' && event.phase === 'start')
  assert.equal(start.inputTruncated, true)
  assert.equal(start.rawInput.truncated, true)
  assert.equal(typeof start.rawInput.preview, 'string')
  assert.ok(Buffer.byteLength(JSON.stringify(start.rawInput), 'utf8') <= 16 * 1024)
  assert.equal(hasLoneSurrogate(start.rawInput), false)
  assert.match(start.rawInput.preview, /😀$/)
})

test('ACP · ASCII tool input keeps the exact UTF-8 byte boundary per field', async (t) => {
  const client = setup(t)
  const events = []
  await client.send({ text: 'tool-input-ascii', onEvent: (event) => events.push(event) })
  const start = events.find((event) => event.type === 'tool' && event.id === 'input-1' && event.phase === 'start')
  assert.equal(start.inputTruncated, true)
  assert.equal(start.rawInput.command, 'x'.repeat(2000))
  assert.equal(start.rawInput.content, 'y'.repeat(2000) + '…')
  assert.equal(Buffer.byteLength(start.rawInput.command, 'utf8'), 2000)
  assert.ok(Buffer.byteLength(JSON.stringify(start.rawInput), 'utf8') <= 16 * 1024)
  assert.equal(hasLoneSurrogate(start.rawInput), false)
})

test('ACP · bypass mode must be confirmed before any prompt is sent', async (t) => {
  const client = setup(t, 'no-bypass')
  await assert.rejects(client.prepare(), { code: 'PERI_MODE' })
  await assert.rejects(client.send({ text: 'blocked' }), { code: 'PERI_MODE' })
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
  await assert.rejects(setup(t, 'no-bypass').send({ text: 'must not run' }), { code: 'PERI_MODE' })
  const missing = createTransport({ command: 'peri-nsh-missing-acp-test-binary', env: { PATH: '' } })
  await assert.rejects(missing.list(), { code: 'ENOENT' })
  await missing.close()
})
