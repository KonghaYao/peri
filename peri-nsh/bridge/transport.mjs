import { realpathSync } from 'node:fs'
import manifest from '../package.json' with { type: 'json' }
import { failure, openRpc } from './transport-rpc.mjs'
import { installationKey, installationRecords, turnChoices } from './plugins.mjs'

const QUEUE_CAPABILITY = 'peri.userInputQueue'
const PLUGIN_CAPABILITY = 'peri.userInputQueue.pluginSelections'
const WORKSPACE_CAPABILITY = 'peri.sessionWorkspaceV1'
const IMAGE_TYPES = new Set(['image/png', 'image/jpeg', 'image/webp', 'image/gif'])
const MAX_TEXT = 16 * 1024 * 1024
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
  // The shipped CLI starts stdio in bypass. Never start a prompt unless the
  // host confirms the requested mode, including after an explicit model change.
  check(find('mode')?.currentValue === 'default', 'Peri 未确认默认审批模式，已阻止发送', 'PERI_MODE')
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

// peri/session_history returns raw persisted envelopes. Never send a raw
// envelope, a system reminder, a tool call or a reasoning block to the UI.
function visibleHistory(payloads) {
  check(Array.isArray(payloads), '宿主未提供只读历史', 'PERI_PROTOCOL')
  const messages = []
  let bytes = 0
  for (const payload of payloads) {
    check(payload?.version === 1, '无法读取此版本的历史记录', 'PERI_PROTOCOL')
    if (payload.type !== 'message') continue
    const { role, content } = payload.message ?? {}
    if (role !== 'user' && role !== 'assistant') continue
    const parts = []
    let images = 0
    if (Array.isArray(content)) {
      // Image sources can contain private URLs or full binary payloads. Only
      // count direct user attachments, never images nested in a tool result.
      for (const block of content) {
        if (block?.type === 'text' && typeof block.text === 'string') parts.push(block.text)
        if (role === 'user' && block?.type === 'image') images++
      }
    }
    const text = typeof content === 'string' ? content : parts.join('')
    if (!text && !images) continue
    const label = images ? '图片 × ' + images : ''
    bytes += Buffer.byteLength(text) + Buffer.byteLength(label)
    check(bytes <= MAX_TEXT && messages.length < 32768, '会话过长，无法完整载入', 'PERI_LIMIT')
    messages.push({ role, text, ...(label ? { files: [label] } : {}) })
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
  let bytes = 0
  let lastMessage
  const status = (text) => onEvent?.({ type: 'status', text })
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
      const { sessionUpdate, content, title, status: state, messageId } = params.update ?? {}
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
        case 'tool_call_update':
          if (title || state) status([title, state].filter(Boolean).join(' · '))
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

  async function configure(configId, value) {
    const result = await rpc.request('session/set_config_option', { sessionId: active, configId, value })
    return optionsFrom(result.configOptions)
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

  async function createSession(sourceId) {
    try {
      const created = await rpc.request(sourceId ? 'session/fork' : 'session/new', {
        sessionId: sourceId,
        cwd,
        mcpServers: [],
      })
      if (!identifier(created.sessionId) || created.sessionId === sourceId) {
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

  async function prepare(sessionId, { allowFork = false } = {}, stop = shutdown.signal) {
    check(typeof allowFork === 'boolean', '分支选择无效')
    if (sessionId != null) await requireScope(sessionId, stop)
    // session/load and session/resume may launch unfinished child work before
    // the client can set permissions. A fork inherits history without recovery.
    const detached = sessionId != null && sessionId !== active
    if (detached) {
      check(allowFork, '此会话仅供查看。要保留原记录并继续，请确认创建分支。', 'PERI_FORK_REQUIRED')
      check(caps.sessionCapabilities?.fork, '此版本的 Peri 不支持会话分支', 'PERI_PROTOCOL')
    }
    if (sessionId == null || detached) {
      await release()
      stop.throwIfAborted()
      await createSession(detached ? sessionId : undefined)
    }
    stop.throwIfAborted()
    const options = await configure('mode', 'default')
    return { sessionId: active, ...options, ...(detached ? { forkedFrom: sessionId } : {}) }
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

  async function send(
    { sessionId, allowFork, text, model, effort, pluginIds = [], images = [], onEvent, onPermission },
    stop,
  ) {
    const prompt = promptBlocks(text, images)
    check(!images.length || caps.promptCapabilities?.image, '当前 Peri 不支持图片')
    check(Array.isArray(pluginIds) && pluginIds.length <= 64 && pluginIds.every(identifier), '插件选择无效')
    if (pluginIds.length) requirePluginSelection()
    let options = await prepare(sessionId, { allowFork }, stop)
    const id = options.sessionId
    const origin = options.forkedFrom ? { forkedFrom: options.forkedFrom } : {}
    onEvent?.({ type: 'session', sessionId: id, ...origin })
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
      ...origin,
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
    prepare: (id, options) => run((stop) => prepare(id, options, stop)),
    load: (id) => run((stop) => load(id, stop)),
    plugins: (expectedSessionId) => run(() => plugins(expectedSessionId)),
    installations: (sessionId) => run(() => installations(sessionId)),
    setPlugin: (params) => run(() => setPlugin(params)),
    send: (params) => run((stop) => send(params, stop), params?.signal),
    close: () => (closing ??= close()),
  }
}
