import assert from 'node:assert/strict'
import { execFile } from 'node:child_process'
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { promisify } from 'node:util'
import { createDot, readConfig } from '../../bridge/dot.mjs'

const run = promisify(execFile)
const dotUrl = new URL('../../bridge/dot.mjs', import.meta.url).href

async function workspace(t) {
  const cwd = await mkdtemp(join(tmpdir(), 'nsh-dot-race-'))
  t.after(() => rm(cwd, { recursive: true, force: true }))
  return { cwd, file: join(cwd, 'workspaces.json') }
}

function child({ cwd, file }, code) {
  const program = `
    import { createDot, saveDotSession } from ${JSON.stringify(dotUrl)}
    const [cwd, file] = process.argv.slice(1)
    ${code}
  `
  return run(process.execPath, ['--input-type=module', '-e', program, cwd, file], { timeout: 45000 })
}

test('dot · concurrent processes recover a crashed writer without losing any workspace', async (t) => {
  const ws = await workspace(t)
  const dead = await child(ws, 'console.log(process.pid)')
  const lock = ws.file + '.write'
  await mkdir(lock)
  await writeFile(join(lock, dead.stdout.trim() + '-' + 'a'.repeat(32)), '')
  const entries = Array.from({ length: 8 }, (_, i) => join(ws.cwd, 'project-' + i))
  await Promise.all(entries.map((cwd) =>
    child({ cwd, file: ws.file }, 'await saveDotSession(file, cwd, "id:" + cwd)'),
  ))
  const { workspaces } = await readConfig(ws.file)
  for (const cwd of entries) assert.deepEqual(workspaces[cwd], { dotSessionId: 'id:' + cwd })
  assert.deepEqual(await readdir(ws.cwd), ['workspaces.json'])
})

test('dot · separate bridge processes share one first creation', async (t) => {
  const ws = await workspace(t)
  const open = () => child(ws, `
    const dots = createDot({ cwd, file, transport: {
      async prepare(sessionId) {
        if (!sessionId) {
          console.log("created")
          await new Promise(resolve => setTimeout(resolve, 100))
          sessionId = "dot-" + process.pid
        }
        return { sessionId }
      }
    }})
    console.log((await dots.get()).sessionId)
  `)
  const outputs = (await Promise.all([open(), open(), open()])).map(({ stdout }) => stdout.trim().split(/\r?\n/))
  assert.equal(outputs.flat().filter((line) => line === 'created').length, 1)
  const saved = (await readConfig(ws.file)).workspaces[ws.cwd].dotSessionId
  assert.deepEqual(outputs.map((lines) => lines.at(-1)), [saved, saved, saved])
})

test('dot · interrupted creation keeps its Mini identity and blocks discovery until commit', async (t) => {
  const ws = await workspace(t)
  const interrupted = await child(ws, `
    await createDot({ cwd, file, transport: {
      async prepare(id, title, model, { creationId }) {
        await new Promise(resolve => process.stdout.write(creationId, resolve))
        process.exit(0)
      }
    }}).get()
  `)
  const key = interrupted.stdout.trim()
  assert.match(key, /^\d{13}-[\da-f-]{36}$/)
  const next = createDot({ ...ws, transport: {
    async prepare(id, title, model, { creationId }) {
      assert.equal(creationId, key)
      return { sessionId: 'dot-' + key }
    },
  } })
  assert.equal((await next.mapping()).dotUnavailable, true)
  assert.equal((await next.get()).sessionId, 'dot-' + key)
  assert.deepEqual(await next.mapping(), { dotSessionId: 'dot-' + key })
  assert.deepEqual(await readdir(ws.cwd), ['workspaces.json'])
})

test('dot · retry a failed pointer write without creating another session', async (t) => {
  const ws = await workspace(t)
  let creates = 0
  const dots = createDot({ ...ws, transport: {
    async prepare() {
      creates++
      await writeFile(ws.file + '.write', 'unavailable')
      return { sessionId: 'dot-1' }
    },
  } })
  await assert.rejects(dots.get(), /配置未保存/)
  await assert.rejects(dots.get(), /配置未保存/)
  assert.equal((await dots.mapping()).dotUnavailable, true)
  assert.equal(await readFile(ws.file + '.write', 'utf8'), 'unavailable')
  await rm(ws.file + '.write')
  assert.equal((await dots.get()).sessionId, 'dot-1')
  assert.equal(creates, 1)
  assert.deepEqual(await dots.mapping(), { dotSessionId: 'dot-1' })
})
