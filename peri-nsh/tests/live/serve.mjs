import { setTimeout as delay } from 'node:timers/promises'
import { parseArgs } from 'node:util'
import { startBridge } from '../../bridge/server.mjs'
import { createTransport } from '../../bridge/transport.mjs'
import { installFixturePlugin, isolatedPeri, requestTestWrite } from './provider.mjs'

async function* paced(chunks, ms = 180) {
  for (const chunk of chunks) {
    yield chunk
    await delay(ms)
  }
}

function answer(request) {
  const input = request.messages.flatMap((m) => (m.role === 'user' ? m.content : []))
  const recent = input.findLast(
    (b) => b.type === 'tool_result' || (b.type === 'text' && !b.text.startsWith('<system-reminder')),
  )
  if (recent?.type === 'tool_result') {
    return paced(['本地模拟 · ', recent.is_error ? '文件未写入。' : '已在临时工作区写入 test-write.txt。'])
  }
  if (recent?.text.trim() === '审批演练') return requestTestWrite
  if (recent?.text.trim() === '停止演练') {
    return paced(
      ['本地模拟 · 可以随时停止\n', ...Array.from({ length: 30 }, (_, i) => `${i + 1} / 30\n`)],
      800,
    )
  }
  const images = input.filter((b) => b.type === 'image').length
  const plugin = input.some((b) => b.text?.includes('kind="plugin_guidance"'))
  const turns = request.messages.filter((m) => m.role === 'assistant').length + 1
  return paced(
    [
      '本地模拟 · ',
      `已收到第 ${turns} 次模型请求。`,
      plugin ? ' 上下文中包含样例插件的使用说明。' : '',
      images ? ` 上下文中有 ${images} 张图片。` : '',
      '\n\n',
      '可以发送「审批演练」测试文件授权，',
      '或发送「停止演练」中断一段较长的回复。',
    ].filter(Boolean),
  )
}

const { values } = parseArgs({ options: { port: { type: 'string' }, dist: { type: 'string' } } })
const port = values.port === undefined ? 49168 : Number(values.port)
const fixture = await isolatedPeri(process.env.PERI_NSH_TEST_BIN, answer, { record: false })
let bridge
try {
  await installFixturePlugin(fixture)
  bridge = await startBridge({
    port,
    dist: values.dist,
    cwd: fixture.options.cwd,
    transport: createTransport(fixture.options),
  })
  console.log('Peri ACP · 本地模拟模型 · ' + bridge.origin + '/')
  if (process.stderr.isTTY) console.error('桌面配对码  ' + bridge.pairingCode)
  await new Promise((resolve) => {
    for (const event of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(event, resolve)
  })
} finally {
  try {
    await bridge?.close()
  } finally {
    await fixture.close()
  }
}
