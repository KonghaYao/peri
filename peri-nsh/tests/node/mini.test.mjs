import { test } from 'node:test'
import { spawn } from 'node:child_process'
import assert from 'node:assert/strict'
import { cp, mkdtemp, mkdir, readFile, realpath, rm, symlink, writeFile } from 'node:fs/promises'
import { once } from 'node:events'
import { setTimeout as wait } from 'node:timers/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { connectMini } from '../../bridge/mini.mjs'
import { miniKey, miniServer } from './mini-fixture.mjs'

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
    assert.equal(args[2], fileURLToPath(new URL('../../../scripts/mini.py', import.meta.url)))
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
  await cp(new URL('../../bridge', import.meta.url), join(client, 'bridge'), { recursive: true })
  await cp(new URL('../../shared', import.meta.url), join(client, 'shared'), { recursive: true })
  await cp(new URL('../../scripts/desktop.mjs', import.meta.url), launcher)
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
