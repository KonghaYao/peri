import assert from 'node:assert/strict'
import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import test from 'node:test'
import { createTransport } from '../../bridge/transport.mjs'
import { installFixturePlugin, isolatedPeri, requestTestWrite } from './provider.mjs'

const binary = process.env.PERI_NSH_TEST_BIN
const timeout = 25_000
const image = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='

async function setup(t, answer) {
  const fixture = await isolatedPeri(binary, answer)
  let client
  t.after(async () => {
    try {
      await client?.close()
    } finally {
      await fixture.close()
    }
  })
  return {
    ...fixture,
    async connect() {
      await client?.close()
      client = createTransport(fixture.options)
      return client
    },
  }
}

test('ACP · split Chinese text, restart, read-only history and confirmed fork', { timeout }, async (t) => {
  const seen = []
  const fixture = await setup(t, (request) => {
    seen.push(request)
    return seen.length === 1 ? ['你好，', 'Peri。'] : ['欢迎回来。']
  })
  const client = await fixture.connect()
  const events = []
  const result = await client.send({ text: '第一问', onEvent: (item) => events.push(item) })
  assert.equal(result.stopReason, 'end_turn')
  assert.equal(result.text, '你好，Peri。')
  assert.equal(events.find((e) => e.type === 'session')?.sessionId, result.sessionId)
  assert.equal(
    events
      .filter((e) => e.type === 'delta')
      .map((e) => e.text)
      .join(''),
    result.text,
  )

  const fresh = await fixture.connect()
  const listing = await fresh.list()
  assert.ok(listing.sessions.some((s) => s.sessionId === result.sessionId))
  const history = await fresh.load(result.sessionId)
  assert.deepEqual(
    history.messages.map((m) => [m.role, m.text]),
    [
      ['user', '第一问'],
      ['assistant', result.text],
    ],
  )
  assert.equal(history.attached, false)
  await assert.rejects(fresh.prepare(result.sessionId), { code: 'PERI_FORK_REQUIRED' })
  await assert.rejects(fresh.send({ sessionId: result.sessionId, text: '继续' }), {
    code: 'PERI_FORK_REQUIRED',
  })
  assert.equal(seen.length, 1)
  assert.equal((await fresh.list()).sessions.length, listing.sessions.length)
  const next = await fresh.send({ sessionId: result.sessionId, text: '继续', allowFork: true })
  assert.notEqual(next.sessionId, result.sessionId)
  assert.equal(next.forkedFrom, result.sessionId)
  assert.equal(next.text, '欢迎回来。')
  assert.equal(seen.length, 2)
  assert.ok(seen[1].messages.some((m) => m.role === 'assistant' && JSON.stringify(m).includes(result.text)))
  assert.equal((await fresh.load(next.sessionId)).attached, true)
  assert.deepEqual((await fresh.load(result.sessionId)).messages, history.messages)
})

test('ACP · model and effort choices and PNG bytes at the provider', { timeout }, async (t) => {
  const fixture = await setup(t)
  const client = await fixture.connect()
  const prepared = await client.prepare()
  assert.ok(prepared.models.some((m) => m.id === 'sonnet'))
  assert.ok(prepared.efforts.some((e) => e.id === 'low'))
  const result = await client.send({
    sessionId: prepared.sessionId,
    text: '附图',
    model: 'sonnet',
    effort: 'low',
    images: [{ mimeType: 'image/png', data: image }],
  })
  assert.equal(result.stopReason, 'end_turn')
  const turn = fixture.calls.find((c) => c.tools?.length)
  assert.equal(turn?.model, 'fixture-secondary')
  const picture = turn.messages.flatMap((m) => m.content).find((b) => b.type === 'image')
  assert.equal(picture?.source.media_type, 'image/png')
  assert.equal(picture?.source.data, image)
  const state = await client.load(result.sessionId)
  assert.equal(state.model, 'sonnet')
  assert.equal(state.effort, 'low')
  assert.deepEqual(state.messages[0], { role: 'user', text: '附图', files: ['图片 × 1'] })
})

test(
  'ACP · an image-only question survives restart and a confirmed fork without exporting the PNG',
  { timeout },
  async (t) => {
    const fixture = await setup(t)
    const client = await fixture.connect()
    const png = { mimeType: 'image/png', data: image }
    const result = await client.send({ text: '', images: [png, png] })
    const expected = [
      { role: 'user', text: '', files: ['图片 × 2'] },
      { role: 'assistant', text: result.text },
    ]
    const fresh = await fixture.connect()
    assert.deepEqual((await fresh.load(result.sessionId)).messages, expected)
    const branch = await fresh.send({ sessionId: result.sessionId, text: '继续', allowFork: true })
    assert.equal(branch.forkedFrom, result.sessionId)
    const history = await fresh.load(branch.sessionId)
    assert.deepEqual(history.messages.slice(0, 2), expected)
    assert.equal(JSON.stringify(history).includes(image), false)
    const turn = fixture.calls.find(
      (call) =>
        call.tools?.length && call.messages.flatMap((m) => m.content).some((block) => block.text === '继续'),
    )
    assert.ok(turn)
    const pictures = turn.messages.flatMap((m) => m.content).filter((b) => b.type === 'image')
    assert.deepEqual(
      pictures.map((p) => p.source.data),
      [image, image],
    )
  },
)

for (const option of ['reject_once', 'allow_once']) {
  test(
    `ACP · explicit ${option} controls an actual file write inside the temporary workspace`,
    { timeout },
    async (t) => {
      let asked = false
      let toolResult
      const fixture = await setup(t, (request) => {
        if (!asked) {
          asked = true
          return requestTestWrite
        }
        toolResult = request.messages
          .flatMap((m) => m.content)
          .find((b) => b.tool_use_id?.startsWith('call_fixture_'))
        return ['完成']
      })
      const client = await fixture.connect()
      const permissions = []
      const result = await client.send({
        text: '验证写入权限',
        onPermission: async (permission) => {
          permissions.push(permission)
          return permission.options.find((o) => o.kind === option)?.id
        },
      })
      assert.equal(result.text, '完成')
      assert.equal(permissions.length, 1)
      assert.match(permissions[0].title, /Write/)
      assert.ok(toolResult, 'provider must observe the tool outcome, even after rejection')
      const file = join(fixture.options.cwd, 'test-write.txt')
      if (option === 'reject_once') {
        assert.equal(toolResult.is_error, true)
        await assert.rejects(readFile(file), { code: 'ENOENT' })
      } else {
        assert.ok(!toolResult.is_error)
        assert.equal(await readFile(file, 'utf8'), 'test only')
      }
    },
  )
}

async function pluginEnabled(settings, id) {
  const { enabledPlugins } = JSON.parse(await readFile(settings, 'utf8'))
  return Array.isArray(enabledPlugins) ? enabledPlugins.includes(id) : Boolean(enabledPlugins[id])
}

test(
  'ACP · selected plugin guidance reaches the model and toggling survives a restart',
  { timeout },
  async (t) => {
    const fixture = await setup(t)
    const { id, settings } = await installFixturePlugin(fixture)
    const client = await fixture.connect()
    const { sessionId } = await client.prepare()
    const plugin = (await client.plugins()).find((p) => p.id === id)
    assert.ok(plugin?.enabled && plugin.toggleSupported)
    const result = await client.send({ sessionId, text: '选择样例插件', pluginIds: [id] })
    assert.equal(result.stopReason, 'end_turn')
    const turn = fixture.calls.find((c) => c.tools?.length)
    const guidance = turn.messages
      .flatMap((m) => m.content)
      .find((b) => b.text?.includes('kind="plugin_guidance"'))
    assert.match(guidance?.text, /selected plugin is sample/)
    for (const enabled of [false, true]) {
      await client.setPlugin({ id, enabled, scope: plugin.scope })
      assert.equal((await client.plugins()).find((p) => p.id === id)?.nextEnabled, enabled)
      // plugin/list represents the current ACP process snapshot until restart.
      assert.equal(await pluginEnabled(settings, id), enabled)
    }
    const fresh = await fixture.connect()
    const next = await fresh.prepare()
    assert.ok((await fresh.plugins()).some((p) => p.id === id && p.enabled))
    await fresh.setPlugin({ sessionId: next.sessionId, id, enabled: false, scope: plugin.scope })
    const restarted = await fixture.connect()
    const after = await restarted.prepare()
    assert.equal(
      (await restarted.installations(after.sessionId)).some((p) => p.id === id),
      false,
    )
    await assert.rejects(
      restarted.setPlugin({
        sessionId: after.sessionId,
        id,
        enabled: true,
        scope: 'user',
      }),
      { code: 'PERI_INVALID' },
    )
    assert.equal(await pluginEnabled(settings, id), false)
  },
)

test(
  'ACP · one plugin selection spans installations while setting changes stay scoped',
  { timeout },
  async (t) => {
    const fixture = await setup(t)
    const { id, settings } = await installFixturePlugin(fixture)
    const cwd = fixture.options.cwd
    const db = join(dirname(settings), 'plugins/installed_plugins.json')
    const records = JSON.parse(await readFile(db, 'utf8'))
    for (const [scope, version] of [
      ['Project', '2.0.0'],
      ['Local', '3.0.0'],
    ]) {
      const root = join(dirname(settings), 'plugins/cache/market/sample', version)
      await mkdir(join(root, '.claude-plugin'), { recursive: true })
      await writeFile(join(root, '.claude-plugin/plugin.json'), JSON.stringify({ name: 'sample', version }))
      records.plugins.push({ ...records.plugins[0], version, install_path: root, scope, projectPath: cwd })
    }
    await writeFile(db, JSON.stringify(records))
    const projectSettings = join(cwd, '.claude/settings.json')
    const localSettings = join(cwd, '.claude/settings.local.json')
    const projectConfig = JSON.stringify({ enabledPlugins: [id] })
    await mkdir(dirname(projectSettings), { recursive: true })
    await writeFile(projectSettings, projectConfig)
    await writeFile(localSettings, projectConfig)

    const client = await fixture.connect()
    const { sessionId } = await client.prepare()
    const installations = await client.installations(sessionId)
    assert.deepEqual(installations.map((p) => p.scope).sort(), ['local', 'project', 'user'])
    assert.ok(installations.every((p) => p.toggleSupported))
    const choices = await client.plugins(sessionId)
    assert.deepEqual(
      choices.map((p) => p.id),
      [id],
    )
    assert.equal(choices[0].enabled, true)
    assert.equal(choices[0].scope, null)
    assert.equal(choices[0].toggleSupported, false)
    await client.send({ sessionId, text: '选择样例插件', pluginIds: [id] })
    const turn = fixture.calls.find((c) => c.tools?.length)
    const hints = turn.messages
      .flatMap((m) => m.content)
      .filter((b) => b.text?.includes('kind="plugin_guidance"'))
    assert.equal(hints.length, 1)
    await client.setPlugin({ id, enabled: false, scope: 'user' })
    assert.equal(await pluginEnabled(settings, id), false)
    assert.equal(await readFile(projectSettings, 'utf8'), projectConfig)
    await client.setPlugin({ sessionId, id, enabled: false, scope: 'project' })
    assert.equal(await pluginEnabled(projectSettings, id), false)
    assert.equal(await readFile(localSettings, 'utf8'), projectConfig)
    await client.setPlugin({ sessionId, id, enabled: false, scope: 'local' })
    assert.equal(await pluginEnabled(localSettings, id), false)
    assert.ok((await client.installations(sessionId)).every((p) => p.enabled && !p.nextEnabled))
  },
)

test('ACP · unconfigured installation reports setup and does not submit a prompt', { timeout }, async (t) => {
  const fixture = await setup(t)
  await writeFile(join(fixture.options.env.HOME, '.peri', 'settings.json'), '{"config":{}}')
  const client = await fixture.connect()
  await assert.rejects(client.send({ text: '无模型' }), { code: 'PERI_SETUP' })
  assert.equal(fixture.calls.length, 0)
})
