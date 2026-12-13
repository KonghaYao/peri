import { once } from 'node:events'
import { mkdir, mkdtemp, realpath, rm, writeFile } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { isAbsolute, join } from 'node:path'

export const requestTestWrite = Symbol('testWrite')
export const requestTestBash = Symbol('testBash')

async function stream(reply, model, chunks, id) {
  const send = (type, fields = {}) => {
    reply.write(`event: ${type}\ndata: ${JSON.stringify({ type, ...fields })}\n\n`)
  }
  reply.writeHead(200, { 'Content-Type': 'text/event-stream' })
  send('message_start', {
    message: {
      id,
      type: 'message',
      role: 'assistant',
      model,
      content: [],
      usage: { input_tokens: 12, output_tokens: 0 },
    },
  })
  if (chunks === requestTestWrite || chunks === requestTestBash) {
    const tool =
      chunks === requestTestWrite
        ? { name: 'Write', input: { file_path: 'test-write.txt', content: 'test only' } }
        : { name: 'Bash', input: { command: 'printf bypass-ok' } }
    const partial_json = JSON.stringify(tool.input)
    send('content_block_start', {
      index: 0,
      content_block: { type: 'tool_use', id: 'call_fixture_' + id, name: tool.name, input: {} },
    })
    send('content_block_delta', { index: 0, delta: { type: 'input_json_delta', partial_json } })
  } else {
    send('content_block_start', { index: 0, content_block: { type: 'text', text: '' } })
    for await (const text of chunks) {
      if (reply.destroyed) return
      send('content_block_delta', { index: 0, delta: { type: 'text_delta', text } })
    }
  }
  send('content_block_stop', { index: 0 })
  const stop_reason = chunks === requestTestWrite || chunks === requestTestBash ? 'tool_use' : 'end_turn'
  send('message_delta', { delta: { stop_reason }, usage: { output_tokens: 7 } })
  send('message_stop')
  reply.end()
}

// The only test double here is the provider. Peri owns the ACP process, its state
// and the conversation database. No credentials or external MCPs are inherited.
export async function isolatedPeri(command, answer = () => ['你好，', 'Peri。'], { record = true } = {}) {
  if (!command || !isAbsolute(command)) throw new Error('Pass the absolute path to a trusted Peri binary')
  const root = await realpath(await mkdtemp(join(tmpdir(), 'peri-nsh-')))
  const cwd = join(root, 'workspace')
  const home = join(root, 'home')
  const settings = join(home, '.peri', 'settings.json')
  const env = {
    HOME: home,
    USERPROFILE: home,
    PATH: '/usr/bin:/bin',
    TMPDIR: root,
    TMP: root,
    TEMP: root,
    TOKIO_WORKER_THREADS: '2',
    RAYON_NUM_THREADS: '2',
    NO_PROXY: 'localhost,127.0.0.1',
    HTTP_PROXY: 'http://127.0.0.1:1',
    HTTPS_PROXY: 'http://127.0.0.1:1',
  }
  const calls = []
  const errors = []
  let sequence = 0
  const server = createServer(async (req, res) => {
    try {
      if (req.method !== 'POST' || req.url.split('?')[0] !== '/v1/messages') {
        throw new Error(`Unexpected provider request ${req.method} ${req.url}`)
      }
      let body = ''
      req.setEncoding('utf8')
      for await (const chunk of req) {
        body += chunk
        if (body.length > 16 * 1024 * 1024) throw new Error('Fixture request is too large')
      }
      const request = JSON.parse(body)
      const id = 'msg_' + ++sequence
      if (record) {
        if (calls.length >= 32) throw new Error('Exceeded fixture request budget')
        calls.push(request)
      }
      // Peri also issues title and follow-up suggestion requests.
      const isTurn = request.tools?.length && !body.includes('<prediction_directive>')
      const chunks = isTurn ? await answer(request, res) : ['本地验收']
      if (!res.destroyed && chunks) await stream(res, request.model, chunks, id)
    } catch (error) {
      if (errors.length < 10) errors.push(error)
      if (!res.headersSent) res.writeHead(400)
      res.end()
    }
  })
  async function close() {
    const closed = new Promise((resolve) => server.close(resolve))
    server.closeAllConnections()
    await closed
    await rm(root, { recursive: true, force: true, maxRetries: 3 })
    if (errors.length) throw new AggregateError(errors, 'Unexpected provider traffic')
  }
  try {
    await mkdir(cwd)
    await mkdir(join(home, '.peri'), { recursive: true })
    server.listen(0, '127.0.0.1')
    await once(server, 'listening')
    const baseUrl = `http://127.0.0.1:${server.address().port}`
    const provider = {
      id: 'nsh-local-fixture',
      type: 'anthropic',
      apiKey: 'local-test-only',
      baseUrl,
      models: { opus: 'fixture-primary', sonnet: 'fixture-secondary' },
    }
    await writeFile(settings, JSON.stringify({ config: { providers: [provider] } }), { mode: 0o600 })
    const args = ['--config-file', settings, '--db-path', join(root, 'threads.db'), 'acp', '--cwd', cwd]
    return {
      options: { command, cwd, args, env },
      calls,
      close,
      baseUrl,
      // Keep bridge state inside the fixture, never the real user config.
      config: join(root, 'peri-nsh', 'workspaces.json'),
    }
  } catch (error) {
    await close()
    throw error
  }
}

export async function installFixturePlugin(fixture) {
  const claude = join(fixture.options.env.HOME, '.claude')
  const install = join(claude, 'plugins/cache/market/sample/1.0.0')
  const settings = join(claude, 'settings.json')
  const id = 'sample@market'
  const manifest = { name: 'sample', version: '1.0.0' }
  await mkdir(join(install, '.claude-plugin'), { recursive: true })
  // The model never invokes the loader. Any unexpected request fails the fixture.
  await writeFile(
    join(install, '.claude-plugin/plugin.json'),
    JSON.stringify({
      ...manifest,
      mcpServers: { sample: { type: 'http', url: fixture.baseUrl + '/mcp', dynamic: true } },
    }),
  )
  await writeFile(
    join(claude, 'plugins/installed_plugins.json'),
    JSON.stringify({
      version: 2,
      plugins: [{ ...manifest, id, marketplace: 'market', install_path: install, scope: 'User' }],
    }),
  )
  await writeFile(settings, JSON.stringify({ enabledPlugins: [id] }))
  return { id, settings }
}
