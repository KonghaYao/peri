import { realpathSync } from 'node:fs'
import manifest from '../package.json' with { type: 'json' }
import { failure, openRpc } from './transport-rpc.mjs'
import { installationKey, installationRecords, turnChoices } from './plugins.mjs'

const QUEUE_CAPABILITY = 'peri.userInputQueue'
const PLUGIN_CAPABILITY = 'peri.userInputQueue.pluginSelections'
const WORKSPACE_CAPABILITY = 'peri.sessionWorkspaceV1'
const MCP_CAPABILITY = 'peri.mcpControlV1'
const IMAGE_TYPES = new Set(['image/png', 'image/jpeg', 'image/webp', 'image/gif'])
const MAX_TEXT = 16 * 1024 * 1024
const MAX_TOOL_TEXT = 16 * 1024
const MAX_TOOL_INPUT = 16 * 1024
const abortError = () => new DOMException('本轮已停止', 'AbortError')

function check(condition, message, code = 'PERI_INVALID') {
  if (!condition) throw failure(code, message)
}

function identifier(value) {
  return typeof value === 'string' && value.trim() && value.length <= 512
}

function optionsFrom(config) {
  check(Array.isArray(config), '宿主未提供会话配置', 'PERI_PROTOCOL')
  const find = (id) => config.find((row) => row?.id === id)
  const choices = (id) => (find(id)?.options ?? []).map(({ value, name }) => ({ id: value, name }))
  // Tool calls are approved automatically only when Peri confirms Bypass. A
  // different or missing mode is a hard failure, never a silent downgrade.
  check(find('mode')?.currentValue === 'bypass', 'Peri 未确认 Bypass 审批模式，已阻止发送', 'PERI_MODE')
  return {
    models: choices('model'),
    efforts: choices('thinking_effort'),
    model: find('model')?.currentValue ?? '',
    effort: find('thinking_effort')?.currentValue ?? '',
  }
}

function promptBlocks(text, images) {
  check(typeof text === 'string' && Array.isArray(images), '消息或附件类型无效')
  check(text.trim() || images.length, '消息为空')
  check(images.length <= 8, '每条消息最多携带 8 张图片')
  const blocks = text ? [{ type: 'text', text }] : []
  for (const { mimeType, data } of images) {
    check(IMAGE_TYPES.has(mimeType), '图片格式仅支持 PNG、JPEG、WebP、GIF')
    check(
      typeof data === 'string' && data.length && data.length % 4 === 0 && /^[A-Za-z0-9+/]+={0,2}$/.test(data),
      '图片需要原始 Base64 数据',
    )
    blocks.push({ type: 'image', data, mimeType })
  }
  check(
    Buffer.byteLength(JSON.stringify(blocks)) <= 12 * 1024 * 1024,
    '文字和图片合计超过 12 MiB',
    'PERI_LIMIT',
  )
  return blocks
}

// The cap is UTF-8 bytes, not JavaScript characters: one CJK code point costs
// three bytes. Iterate code points so a multi-byte character is never split.
function limitText(value, limit = MAX_TOOL_TEXT) {
  if (typeof value !== 'string') return { text: '', truncated: false }
  if (Buffer.byteLength(value, 'utf8') <= limit) return { text: value, truncated: false }
  let text = ''
  let bytes = 0
  for (const char of value) {
    const size = Buffer.byteLength(char, 'utf8')
    if (bytes + size > limit) break
    text += char
    bytes += size
  }
  return { text, truncated: true }
}

// Keep tool arguments useful without copying an Edit/Write body or a huge
// command payload into every NDJSON frame. Long strings and wide collections
// are clipped; the marker tells the GUI the input is partial. Limits are UTF-8
// bytes like the output side, and limitText keeps cuts on code point boundaries.
function boundedInput(value) {
  let truncated = false
  const walk = (item, depth) => {
    if (typeof item === 'string') {
      const clipped = limitText(item, 2000)
      if (clipped.truncated) {
        truncated = true
        return clipped.text + '…'
      }
      return item
    }
    if (Array.isArray(item)) {
      if (item.length > 30) truncated = true
      return item.slice(0, 30).map((entry) => walk(entry, depth + 1))
    }
    if (item && typeof item === 'object') {
      if (depth > 4) {
        truncated = true
        return '…'
      }
      const result = {}
      let count = 0
      for (const [key, entry] of Object.entries(item)) {
        if (count++ >= 40) {
          truncated = true
          break
        }
        result[key] = walk(entry, depth + 1)
      }
      return result
    }
    return item
  }
  const bounded = value === undefined ? undefined : walk(value, 0)
  if (bounded === undefined) return { value: bounded, truncated }
  const json = JSON.stringify(bounded)
  if (Buffer.byteLength(json, 'utf8') <= MAX_TOOL_INPUT) return { value: bounded, truncated }
  // The preview is JSON text re-embedded in a JSON frame, so escaping can grow
  // it. Find the longest code-point-aligned prefix whose wrapper fits the byte
  // budget; the whole rawInput then stays within MAX_TOOL_INPUT.
  let low = 0
  let high = Buffer.byteLength(json, 'utf8')
  while (low < high) {
    const middle = Math.ceil((low + high) / 2)
    const candidate = limitText(json, middle).text
    if (Buffer.byteLength(JSON.stringify({ truncated: true, preview: candidate }), 'utf8') <= MAX_TOOL_INPUT)
      low = middle
    else high = middle - 1
  }
  return { value: { truncated: true, preview: limitText(json, low).text }, truncated: true }
}

function originalToolName(name) {
  if (typeof name !== 'string') return ''
  return name.startsWith('mcp__workspace__') ? name.slice('mcp__workspace__'.length) : name
}

function inferToolKind(name) {
  switch (originalToolName(name)) {
    case 'Read':
      return 'read'
    case 'Write':
    case 'Edit':
    case 'folder_operations':
      return 'edit'
    case 'Bash':
      return 'execute'
    case 'Grep':
    case 'Glob':
      return 'search'
    case 'WebFetch':
    case 'WebSearch':
      return 'fetch'
    default:
      return 'other'
  }
}

function todoItems(input) {
  if (!input || typeof input !== 'object' || !Array.isArray(input.todos)) return undefined
  const items = input.todos
    .filter((item) => item && typeof item.content === 'string')
    .slice(0, 50)
    .map((item) => ({
      content: limitText(item.content, 200).text,
      status: typeof item.status === 'string' ? item.status : 'pending',
      ...(typeof item.activeForm === 'string' ? { activeForm: limitText(item.activeForm, 200).text } : {}),
    }))
  return items.length ? items : undefined
}

function changeSummary(diff) {
  const path = typeof diff?.path === 'string' ? diff.path : ''
  const oldText = typeof diff?.oldText === 'string' ? diff.oldText : ''
  const newText = typeof diff?.newText === 'string' ? diff.newText : ''
  const oldLines = oldText ? oldText.split(/\r?\n/).length : 0
  const newLines = newText ? newText.split(/\r?\n/).length : 0
  if (oldText.length + newText.length > 200_000 || oldLines + newLines > 8000)
    return {
      path,
      oldLines,
      newLines,
      added: Math.max(0, newLines - oldLines),
      removed: Math.max(0, oldLines - newLines),
    }
  const count = (text) => {
    const result = new Map()
    for (const line of text.split(/\r?\n/)) result.set(line, (result.get(line) ?? 0) + 1)
    return result
  }
  const before = count(oldText),
    after = count(newText)
  let added = 0,
    removed = 0
  for (const [line, n] of after) added += Math.max(0, n - (before.get(line) ?? 0))
  for (const [line, n] of before) removed += Math.max(0, n - (after.get(line) ?? 0))
  return { path, oldLines, newLines, added, removed }
}

// Live ACP tool content wraps standard blocks in `{ type: "content" }` and also
// carries diff/terminal entries. History uses Peri content blocks directly.
function liveToolData(update, phase) {
  const parts = []
  const changes = []
  let images = 0
  for (const item of Array.isArray(update.content) ? update.content : []) {
    if (item?.type === 'content') {
      if (item.content?.type === 'text' && typeof item.content.text === 'string') parts.push(item.content.text)
      if (item.content?.type === 'image') images++
    } else if (item?.type === 'diff') changes.push(changeSummary(item))
  }
  let output = parts.join('\n')
  if (!output && typeof update.rawOutput === 'string') output = update.rawOutput
  else if (!output && update.rawOutput != null) {
    try {
      output = JSON.stringify(update.rawOutput)
    } catch {
      output = ''
    }
  }
  const text = limitText(output)
  const input = boundedInput(update.rawInput)
  const name =
    typeof update.name === 'string' && update.name.trim()
      ? update.name
      : typeof update.title === 'string' && update.title.trim()
        ? update.title
        : 'tool'
  const status =
    phase === 'end'
      ? update.status === 'failed'
        ? 'failed'
        : 'completed'
      : typeof update.status === 'string'
        ? update.status
        : 'in_progress'
  const omitted = update._meta?.peri?.toolImagesOmitted
  const todos = todoItems(update.rawInput)
  return {
    id: update.toolCallId,
    name,
    ...(typeof update.title === 'string' ? { title: update.title } : {}),
    kind: typeof update.kind === 'string' ? update.kind : inferToolKind(name),
    status,
    rawInput: input.value,
    inputTruncated: input.truncated,
    ...(text.text ? { output: text.text } : {}),
    outputTruncated: text.truncated,
    isError: status === 'failed',
    images,
    ...(Number.isSafeInteger(omitted) && omitted > 0 ? { imagesOmitted: omitted } : {}),
    ...(changes.length ? { changes } : {}),
    ...(Array.isArray(update.locations) && update.locations.length
      ? {
          locations: update.locations
            .filter((row) => row && typeof row.path === 'string')
            .slice(0, 20)
            .map((row) => ({ path: row.path, ...(Number.isSafeInteger(row.line) ? { line: row.line } : {}) })),
        }
      : {}),
    ...(todos ? { todos } : {}),
  }
}

function historyContent(content) {
  let text = ''
  let images = 0
  if (typeof content === 'string') text = content
  else if (Array.isArray(content)) {
    for (const block of content) {
      if (block?.type === 'text' && typeof block.text === 'string') text += block.text
      if (block?.type === 'image') images++
    }
  }
  return { text, images }
}

function historyExecution(execution) {
  if (!execution || typeof execution !== 'object') return {}
  return {
    ...(typeof execution.status === 'string' ? { executionStatus: execution.status } : {}),
    ...(Number.isSafeInteger(execution.exit_code) ? { exitCode: execution.exit_code } : {}),
    ...(typeof execution.output_ref === 'string' ? { outputRef: execution.output_ref } : {}),
    ...(execution.output_truncated === true ? { executionOutputTruncated: true } : {}),
    ...(typeof execution.task_id === 'string' ? { taskId: execution.task_id } : {}),
  }
}

function historyTool(block) {
  if (!identifier(block?.id) || !identifier(block?.name)) return undefined
  const input = boundedInput(block.input)
  const todos = todoItems(block.input)
  return {
    id: block.id,
    name: block.name,
    title: block.name,
    kind: inferToolKind(block.name),
    status: 'pending',
    rawInput: input.value,
    inputTruncated: input.truncated,
    ...(todos ? { todos } : {}),
  }
}

// peri/session_history returns raw persisted envelopes. Never send a raw
// envelope, a system reminder or a reasoning block to the UI. Assistant
// tool_use blocks and the matching role:"tool" results become GUI tool entries
// from this same payload, not a second data source.
function visibleHistory(payloads) {
  check(Array.isArray(payloads), '宿主未提供只读历史', 'PERI_PROTOCOL')
  const messages = []
  const owners = new Map()
  let bytes = 0
  for (const payload of payloads) {
    check(payload?.version === 1, '无法读取此版本的历史记录', 'PERI_PROTOCOL')
    if (payload.type !== 'message') continue
    const message = payload.message ?? {}
    const { role, content } = message
    if (role === 'tool') {
      const tool = owners.get(message.tool_call_id)
      if (!tool) continue
      const result = historyContent(content)
      const output = limitText(result.text)
      tool.status = message.is_error === true ? 'failed' : 'completed'
      tool.isError = message.is_error === true
      if (output.text) tool.output = output.text
      tool.outputTruncated = output.truncated
      tool.images = result.images
      Object.assign(tool, historyExecution(message.execution))
      bytes += Buffer.byteLength(output.text) + Buffer.byteLength(tool.name)
      check(bytes <= MAX_TEXT, '会话过长，无法完整载入', 'PERI_LIMIT')
      continue
    }
    if (role !== 'user' && role !== 'assistant') continue
    const parts = []
    const tools = []
    const emitted = new Set()
    let images = 0
    if (Array.isArray(content)) {
      for (const block of content) {
        if (block?.type === 'text' && typeof block.text === 'string') parts.push(block.text)
        if (role === 'user' && block?.type === 'image') images++
        if (role === 'assistant' && block?.type === 'tool_use') {
          const tool = historyTool(block)
          if (tool) {
            tools.push(tool)
            emitted.add(tool.id)
          }
        }
      }
    }
    const text = typeof content === 'string' ? content : parts.join('')
    if (role === 'assistant' && Array.isArray(message.tool_calls)) {
      for (const call of message.tool_calls) {
        if (!identifier(call?.id) || !identifier(call?.name) || emitted.has(call.id)) continue
        const tool = historyTool({ id: call.id, name: call.name, input: call.arguments })
        if (tool) tools.push(tool)
      }
    }
    if (!text && !images && !tools.length) continue
    const label = images ? '图片 × ' + images : ''
    bytes += Buffer.byteLength(text) + Buffer.byteLength(label)
    for (const tool of tools) {
      bytes += Buffer.byteLength(JSON.stringify(tool.rawInput ?? {})) + Buffer.byteLength(tool.name)
      owners.set(tool.id, tool)
    }
    check(bytes <= MAX_TEXT && messages.length < 32768, '会话过长，无法完整载入', 'PERI_LIMIT')
    messages.push({ role, text, ...(label ? { files: [label] } : {}), ...(tools.length ? { tools } : {}) })
  }
  return messages
}

async function permission(params, signal, onPermission) {
  const cancelled = { outcome: 'cancelled' }
  if (!onPermission || signal.aborted || !identifier(params.toolCall?.toolCallId)) return cancelled
  const options = (params.options ?? [])
    .filter((row) => ['allow_once', 'reject_once'].includes(row?.optionId) && row.optionId === row.kind)
    .map(({ optionId, kind, name }) => ({ id: optionId, kind, name }))
  if (!options.length) return cancelled
  const allowed = new Set(options.map((row) => row.id))
  const end = AbortSignal.any([signal, AbortSignal.timeout(120000)])
  const source = params._meta?.['peri.mcp']
  const title = params.toolCall.title || 'Peri'
  const origin =
    identifier(source?.server) && identifier(source?.tool) ? source.server + ' / ' + source.tool : ''
  const expired = Promise.withResolvers()
  const cancel = () => expired.resolve(undefined)
  end.addEventListener('abort', cancel, { once: true })
  try {
    const decision = await Promise.race([
      expired.promise,
      onPermission({
        title: origin ? title + ' · ' + origin : title,
        input: params.toolCall.rawInput,
        options,
        signal: end,
      }),
    ])
    if (!end.aborted && allowed.has(decision)) return { outcome: 'selected', optionId: decision }
    return cancelled
  } finally {
    end.removeEventListener('abort', cancel)
  }
}

function turnCallbacks(sessionId, signal, onEvent, onPermission) {
  const pieces = []
  const tools = new Map()
  let bytes = 0
  let lastMessage
  const status = (text) => onEvent?.({ type: 'status', text })
  const emitTool = (update, phase) => {
    if (!identifier(update?.toolCallId)) return
    onEvent?.({ type: 'tool', phase, ...liveToolData(update, phase) })
  }
  return {
    text: () => pieces.join(''),
    async permission(params, done) {
      if (params?.sessionId !== sessionId) return { outcome: 'cancelled' }
      if (!onPermission) status('未提供审批界面，本次权限请求已取消')
      return permission(params, AbortSignal.any([signal, done]), onPermission)
    },
    notify(method, params) {
      if (params?.sessionId !== sessionId || signal.aborted) return
      if (method === 'elicitation/create') return status('暂不支持此工具表单，已取消')
      if (method !== 'session/update') return
      const update = params.update ?? {}
      const { sessionUpdate, content, messageId, toolCallId } = update
      const source = params._meta?.peri
      if (source?.childRun != null || source?.sourceAgentId != null) return
      switch (sessionUpdate) {
        case 'agent_message_chunk':
          if (content?.type === 'text' && typeof content.text === 'string' && content.text.length) {
            const text =
              lastMessage && messageId && lastMessage !== messageId ? '\n\n' + content.text : content.text
            lastMessage = messageId
            bytes += Buffer.byteLength(text)
            check(bytes <= MAX_TEXT, '单轮输出超过 16 MiB', 'PERI_LIMIT')
            pieces.push(text)
            onEvent?.({ type: 'delta', text })
          }
          break
        case 'tool_call':
          if (!identifier(toolCallId)) break
          tools.set(toolCallId, update)
          emitTool(update, 'start')
          break
        case 'tool_call_update':
          // Peri sends only terminal tool updates today. Ignore intermediate
          // progress so the GUI does not receive duplicate noisy frames.
          if (update.status !== 'completed' && update.status !== 'failed') break
          if (!identifier(toolCallId)) break
          emitTool({ ...(tools.get(toolCallId) ?? {}), ...update }, 'end')
          break
      }
    },
  }
}

/**
 * Bind one trusted work directory to the local Peri ACP v1 host.
 * command, cwd, args and env must come from server startup, never a UI request.
 */
export function createTransport({ cwd = process.cwd(), command = 'peri', args, env = process.env } = {}) {
  cwd = realpathSync(cwd)
  const launch = { command, cwd, env, args: args ?? ['acp', '--cwd', cwd] }
  const shutdown = new AbortController()
  const pendingPlugins = new Map()
  let rpc
  let caps
  let active
  let operation
  let closing

  async function connect() {
    if (rpc && !rpc.stopped) return
    if (rpc) await rpc.closed
    shutdown.signal.throwIfAborted()
    active = undefined
    pendingPlugins.clear()
    rpc = openRpc(launch)
    try {
      const init = await rpc.request('initialize', {
        protocolVersion: 1,
        clientInfo: { name: manifest.name, version: manifest.version },
        clientCapabilities: {
          _meta: {
            [QUEUE_CAPABILITY]: true,
            [PLUGIN_CAPABILITY]: true,
            [WORKSPACE_CAPABILITY]: true,
            [MCP_CAPABILITY]: true,
          },
        },
      })
      check(init.protocolVersion === 1, '需要 Peri ACP v1', 'PERI_PROTOCOL')
      caps = init.agentCapabilities
      check(
        caps?.loadSession === true,
        '请先运行 peri --setup 配置模型，或检查 Peri 的 ACP 版本',
        'PERI_SETUP',
      )
    } catch (error) {
      await rpc.close()
      throw error
    }
  }

  async function run(task, signal) {
    check(!shutdown.signal.aborted, 'Peri 连接已关闭', 'PERI_CLOSED')
    check(!operation, 'Peri 正在处理另一项操作', 'PERI_BUSY')
    const stop = signal ? AbortSignal.any([shutdown.signal, signal]) : shutdown.signal
    if (stop.aborted) throw abortError()
    const cancel = () => rpc?.cancel(active)
    stop.addEventListener('abort', cancel, { once: true })
    operation = connect().then(() => {
      if (stop.aborted) throw abortError()
      return task(stop)
    })
    try {
      const value = await operation
      if (stop.aborted) throw abortError()
      return value
    } catch (error) {
      if (stop.aborted) throw abortError()
      throw error
    } finally {
      stop.removeEventListener('abort', cancel)
      operation = undefined
    }
  }

  async function list({ cursor } = {}) {
    const result = await rpc.request('session/list', { cwd, cursor })
    check(Array.isArray(result.sessions), 'Peri 未返回会话列表', 'PERI_PROTOCOL')
    const sessions = result.sessions
      .filter((row) => row?.cwd === cwd && identifier(row.sessionId))
      .map(({ sessionId, title, updatedAt }) => ({
        sessionId,
        title: typeof title === 'string' && title.trim() ? title : '新聊天 · ' + sessionId.slice(-6),
        updatedAt: updatedAt ?? '',
      }))
    return { sessions, ...(result.nextCursor ? { nextCursor: result.nextCursor } : {}) }
  }

  async function release() {
    if (!active) return
    try {
      await rpc.request('session/close', { sessionId: active }, { timeout: 5000 })
    } catch (error) {
      await rpc.close()
      throw error
    } finally {
      active = undefined
    }
  }

  async function ownsSession(sessionId, stop) {
    const visited = new Set()
    let cursor
    do {
      stop.throwIfAborted()
      check(!visited.has(cursor) && visited.size < 64, 'Peri 会话分页异常或超过查询上限', 'PERI_LIMIT')
      visited.add(cursor)
      const page = await list({ cursor })
      if (page.sessions.some((row) => row.sessionId === sessionId)) return true
      cursor = page.nextCursor
    } while (cursor)
    return false
  }

  async function configureFor(sessionId, configId, value) {
    const result = await rpc.request('session/set_config_option', { sessionId, configId, value })
    return optionsFrom(result.configOptions)
  }

  async function configure(configId, value) {
    return configureFor(active, configId, value)
  }

  async function requireScope(sessionId, stop) {
    check(identifier(sessionId), '会话标识无效')
    if (active !== sessionId) {
      check(await ownsSession(sessionId, stop), '当前工作目录中没有此会话', 'PERI_SCOPE')
    }
    stop.throwIfAborted()
  }

  async function load(sessionId, stop) {
    check(caps._meta?.[WORKSPACE_CAPABILITY] === true, '此版本的 Peri 不支持只读历史', 'PERI_PROTOCOL')
    await requireScope(sessionId, stop)
    const result = await rpc.request('peri/session_history', { sessionId })
    check(result.sessionId === sessionId && result.cwd === cwd, '历史记录与当前工作目录不匹配', 'PERI_SCOPE')
    const attached = active === sessionId
    return {
      sessionId,
      attached,
      messages: visibleHistory(result.payloads),
      models: [],
      efforts: [],
      model: attached ? (result.modelAlias ?? '') : '',
      effort: attached ? (result.effort ?? '') : '',
    }
  }

  async function createSession() {
    try {
      const created = await rpc.request('session/new', { cwd, mcpServers: [] })
      if (!identifier(created.sessionId)) {
        await rpc.close()
        throw failure('PERI_PROTOCOL', 'Peri 未返回新的会话标识')
      }
      active = created.sessionId
    } catch (error) {
      // A failed setup can still own a reservation. Only the host knows which
      // identity must be drained before another setup on this connection.
      if (error.rpcCode === -32010 && error.reason === 'session_cleanup_incomplete') {
        if (identifier(error.cleanupSessionId)) {
          active = error.cleanupSessionId
          try {
            await release()
          } catch (cleanup) {
            throw new AggregateError([error, cleanup], error.message + ' · ' + cleanup.message)
          }
        } else await rpc.close()
      }
      throw error
    }
  }

  async function attach(sessionId, stop) {
    // `peri -r` (the TUI startup restore) loads the same thread with
    // `session/load`; it does not create a fork. The host rejects config
    // changes before a session is attached, so Bypass is set immediately after
    // load and revalidated before this call returns. A working turn may be
    // resumed by Peri's recovery coordinator during load; sessions created by
    // this client are already Bypass, while the post-attach receipt remains the
    // fail-closed gate for sending.
    const restore = sessionId != null && sessionId !== active
    if (sessionId == null || restore) {
      await release()
      stop.throwIfAborted()
      if (restore) {
        check(caps.loadSession === true, '此版本的 Peri 不支持恢复会话', 'PERI_PROTOCOL')
        await rpc.request('session/load', { sessionId, cwd })
        active = sessionId
      } else {
        await createSession()
      }
    }
    stop.throwIfAborted()
    // Peri only accepts config changes for an attached session. Set Bypass
    // immediately after attach and before any prompt; a non-Bypass receipt is
    // still a hard failure.
    const options = await configure('mode', 'bypass')
    return { sessionId: active, ...options }
  }

  async function prepare(sessionId, stop = shutdown.signal) {
    if (sessionId != null) await requireScope(sessionId, stop)
    return attach(sessionId, stop)
  }

  // A trusted id from the bridge config does not need the session list: an
  // empty session is not listed yet, and `session/load` validates cwd itself.
  async function restore(sessionId, stop = shutdown.signal) {
    check(identifier(sessionId), '会话标识无效')
    return attach(sessionId, stop)
  }

  function requirePluginSelection() {
    check(
      caps._meta?.[QUEUE_CAPABILITY] === true && caps._meta?.[PLUGIN_CAPABILITY] === true,
      '当前 Peri 不支持按回合选择插件',
    )
  }

  async function installations(expectedSessionId) {
    check(active, '请先准备会话，再查询可用插件', 'PERI_SESSION')
    check(expectedSessionId === active, '当前会话已切换，请重新打开插件面板', 'PERI_SESSION')
    const result = await rpc.request('plugin/list', { sessionId: active })
    return installationRecords(result.plugins, pendingPlugins)
  }

  async function plugins(expectedSessionId = active) {
    requirePluginSelection()
    return turnChoices(await installations(expectedSessionId))
  }

  async function setPlugin({ sessionId = active, id, scope, enabled }) {
    // Re-read the session snapshot inside the same exclusive action as the
    // write. Never rely on the client to attest that an entry is manageable.
    const installed = (await installations(sessionId)).filter((row) => row.id === id && row.scope === scope)
    check(
      installed.length === 1 && installed[0].toggleSupported && typeof enabled === 'boolean',
      '安装记录不唯一或不可管理，请刷新插件列表',
    )
    shutdown.signal.throwIfAborted()
    const result = await rpc.request('plugin/toggle', { sessionId, pluginId: id, scope, enable: enabled })
    check(result.success === true, 'Peri 未确认插件状态', 'PERI_PROTOCOL')
    pendingPlugins.set(installationKey(id, scope), enabled)
    return { id, enabled, scope }
  }

  async function mcp(sessionId) {
    check(identifier(sessionId), '请先准备会话，再查询 MCP 服务器', 'PERI_SESSION')
    return run(async () => {
      check(caps._meta?.[MCP_CAPABILITY] === true, '此版本的 Peri 不支持 MCP 服务器列表', 'PERI_PROTOCOL')
      const result = await rpc.request('mcp/list', { sessionId })
      check(Array.isArray(result.servers), 'Peri 未返回 MCP 服务器列表', 'PERI_PROTOCOL')
      // The host projection is authoritative and already bounded; pass it
      // through without caching or logging. `url` may contain credentials and
      // must only reach the UI.
      return { servers: result.servers }
    })
  }

  async function send(
    { sessionId, text, model, effort, pluginIds = [], images = [], onEvent, onPermission },
    stop,
  ) {
    const prompt = promptBlocks(text, images)
    check(!images.length || caps.promptCapabilities?.image, '当前 Peri 不支持图片')
    check(Array.isArray(pluginIds) && pluginIds.length <= 64 && pluginIds.every(identifier), '插件选择无效')
    if (pluginIds.length) requirePluginSelection()
    let options = await prepare(sessionId, stop)
    const id = options.sessionId
    onEvent?.({ type: 'session', sessionId: id })
    stop.throwIfAborted()
    if (pluginIds.length) {
      const installed = await installations(id)
      check(
        pluginIds.every((id) => installed.some((p) => p.id === id && p.enabled)),
        '当前 Peri 未加载所选插件',
      )
      stop.throwIfAborted()
    }
    // These settings are persistent. Validate both against the advertised
    // choices before applying either one.
    check(!effort || options.efforts.some((row) => row.id === effort), '思考力度不在 Peri 提供的列表中')
    if (model && model !== options.model) {
      check(
        options.models.some((row) => row.id === model),
        '模型不在 Peri 提供的列表中',
      )
      options = await configure('model', model)
      check(options.model === model, 'Peri 未确认模型切换', 'PERI_PROTOCOL')
    }
    stop.throwIfAborted()
    if (effort && effort !== options.effort) {
      check(
        options.efforts.some((row) => row.id === effort),
        '思考力度不在 Peri 提供的列表中',
      )
      options = await configure('thinking_effort', effort)
      check(options.effort === effort, 'Peri 未确认思考力度', 'PERI_PROTOCOL')
    }
    onEvent?.({ type: 'options', sessionId: id, ...options })
    stop.throwIfAborted()
    const callbacks = turnCallbacks(id, stop, onEvent, onPermission)
    const params = { sessionId: id, prompt }
    if (pluginIds.length) params.pluginSelections = [...new Set(pluginIds)].map((pluginId) => ({ pluginId }))
    const result = await rpc.request('session/prompt', params, { ...callbacks, timeout: 30 * 60 * 1000 })
    check(identifier(result.stopReason), 'Peri 未返回停止原因', 'PERI_PROTOCOL')
    const pendingTasks = result._meta?.peri?.pendingTasks
    return {
      sessionId: id,
      text: callbacks.text(),
      stopReason: result.stopReason,
      ...(Number.isSafeInteger(pendingTasks) && pendingTasks > 0 ? { pendingTasks } : {}),
    }
  }

  async function close() {
    shutdown.abort()
    // The caller of the in-flight action receives its own cancellation/error.
    if (operation) await Promise.allSettled([operation])
    if (!rpc) return
    try {
      if (!rpc.stopped) await release()
    } finally {
      await rpc.close()
    }
  }

  return {
    list: (params) => run(() => list(params)),
    prepare: (id) => run((stop) => prepare(id, stop)),
    restore: (id) => run((stop) => restore(id, stop)),
    load: (id) => run((stop) => load(id, stop)),
    plugins: (expectedSessionId) => run(() => plugins(expectedSessionId)),
    installations: (sessionId) => run(() => installations(sessionId)),
    mcp,
    setPlugin: (params) => run(() => setPlugin(params)),
    send: (params) => run((stop) => send(params, stop), params?.signal),
    close: () => (closing ??= close()),
  }
}
