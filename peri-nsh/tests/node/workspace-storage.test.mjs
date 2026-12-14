import assert from 'node:assert/strict'
import { mkdtemp, readdir, readFile, rm, unlink } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { openRecord } from '../../src/storage/record.ts'

const key = 'peri.nsh.mini:/one'
const original = '{"drafts":{}}'
const first = '{"drafts":{"a":"first"}}'
const second = '{"drafts":{"b":"second"}}'

test('Web tabs check authoritative storage while holding the lock, even before change events', async () => {
  const { id } = JSON.parse(await readFile(new URL('../../nsh.json', import.meta.url)))
  const slot = 'nsh:' + id + ':' + key
  let stored = original
  let active = false
  let pending = Promise.resolve()
  const locks = {
    request(name, action) {
      assert.equal(name, slot)
      pending = pending.then(async () => {
        active = true
        try { return await action() } finally { active = false }
      })
      return pending
    },
  }
  const localStorage = {
    getItem(name) {
      assert.equal(name, slot)
      return stored
    },
  }
  const storage = {
    getItem: async () => original, // stale per-tab cache
    async setItem(name, value) {
      assert.equal(active, true)
      assert.equal(name, key)
      await Promise.resolve()
      stored = value
    },
  }
  const open = () => openRecord(key, storage, null, { document: {}, navigator: { locks }, localStorage })
  const [a, b] = await Promise.all([open(), open()])
  assert.deepEqual(await Promise.all([a.save(first), b.save(second)]), [true, false])
  assert.equal((await open()).raw, first)
  assert.equal(await a.save(second), true)
  assert.equal((await open()).raw, second)
  const unsupported = await openRecord(key, storage, null, { document: {}, localStorage })
  await assert.rejects(unsupported.save(first), /Web Locks/)
  assert.equal(stored, second)
})

test('desktop CAS admits one writer on creation and each subsequent revision, preserving the previous record', async t => {
  const root = await mkdtemp(join(tmpdir(), 'nsh-workspace-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  const storage = { getItem: async () => original, setItem: assert.fail }
  const open = () => openRecord(key, storage, root)
  let saved = original
  for (let i = 0; i < 3; i++) {
    const [a, b] = await Promise.all([open(), open()])
    assert.equal(a.raw, saved)
    assert.equal(b.raw, saved)
    const results = await Promise.all([a.save(first), b.save(second)])
    assert.equal(results.filter(Boolean).length, 1)
    saved = results[0] ? first : second
    assert.equal((await open()).raw, saved)
    assert.equal(await (results[0] ? b : a).save(original), false)
    assert.equal((await open()).raw, saved)
  }
  const publisher = await open()
  const [published, readers] = await Promise.all([
    publisher.save(original),
    Promise.all(Array.from({ length: 8 }, open)),
  ])
  assert.equal(published, true)
  for (const reader of readers) assert.ok([saved, original].includes(reader.raw))
  const dir = join(root, 'workspaces')
  const folder = join(dir, (await readdir(dir))[0])
  const [marker] = await readdir(join(folder, 'current'))
  assert.deepEqual((await readdir(folder)).sort(), ['current', marker + '.json'].sort())
  await unlink(join(folder, marker + '.json'))
  await assert.rejects(open(), { code: 'ENOENT' })
})
