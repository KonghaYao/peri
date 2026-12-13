import { createHash, randomUUID } from 'node:crypto'
import { HttpError } from './http-input.mjs'

const sessions = '/v1/agents/sessions'
const scopeError = () => new HttpError(409, '当前工作区没有这个 Mini 会话', 'PERI_SCOPE')
export const protocolError = (cause) =>
  new HttpError(502, 'Mini 返回的会话数据不完整，请重新读取历史', undefined, { cause })
const errors = new Map([
  ['unknown_agent', '找不到这个 Mini 会话'],
  ['session_conflict', '会话状态已变化，请重新打开会话'],
  ['turn_in_progress', '该会话有正在执行的回合，请重新打开会话继续观察'],
  ['model_not_supported', 'Mini 不支持该模型，请留空使用部署默认模型'],
  ['input_conflict', '消息标识已用于其他输入，请重新读取历史'],
  ['required_action_settled', '此请求已处理或过期'],
  ['unknown_required_action', '会话已没有此待答请求'],
  ['required_action_settlement_failed', '答复状态尚未确认，请用相同内容重试'],
  ['unsupported_contract', 'Mini API 版本或功能不匹配'],
  ['queue_unavailable', 'Mini 未能启动回合，请核对历史后重新发送'],
  ['invalid_input', 'Mini 拒绝了请求，请检查输入内容'],
])

function failure(status, code) {
  if (code === 'items_scan_limit') return new HttpError(502, '历史消息超出单页读取上限', 'ITEMS_SCAN_LIMIT')
  if (status === 404 && code === 'unknown_agent') return scopeError()
  if (status === 401) return new HttpError(502, 'Mini 鉴权失败，请检查服务端密钥')
  // Gateway/provider messages can contain connection details or user input.
  const message = errors.get(code) ?? 'Mini 请求失败（HTTP ' + status + '）'
  return new HttpError([400, 409, 413, 422].includes(status) ? status : 502, message)
}

export function createAgentClient({ cwd, baseUrl, apiKey, fetch: request = globalThis.fetch }) {
  if (!/^http:\/\/127\.0\.0\.1:[1-9]\d{0,4}\/?$/.test(baseUrl)) throw new Error('仅支持本机 Mini 地址')
  const origin = new URL(baseUrl)
  if (typeof apiKey !== 'string' || !/^[!-~]{16,}$/.test(apiKey)) throw new Error('请提供有效的 Mini 密钥')
  const workspace = createHash('sha256').update(cwd).digest('hex')
  const prefix = 'nsh-' + workspace + '-'
  const closed = new AbortController()

  function path(id) {
    if (typeof id !== 'string' || !id.startsWith(prefix) ||
        !/^\d{13}-[0-9a-f-]{36}$/.test(id.slice(prefix.length))) throw scopeError()
    return sessions + '/' + id
  }

  function scoped(value, id) {
    path(id)
    if (value?.id !== id || value.logicalId !== id || value.environment?.type !== 'none' ||
        value.metadata?.nsh_workspace !== workspace) throw scopeError()
    return value
  }

  async function call(route, { signal, body, key, stream = false, expected = 200 } = {}) {
    const timer = new AbortController()
    const deadline = setTimeout(() => timer.abort(), 25_000)
    const combined = AbortSignal.any([closed.signal, timer.signal, ...(signal ? [signal] : [])])
    try {
      const response = await request(origin.origin + route, {
        method: body ? 'POST' : 'GET',
        headers: {
          Authorization: 'Bearer ' + apiKey,
          'OpenAI-Beta': 'agents=v1',
          'x-peri-swarm-expect': '1',
          Accept: stream ? 'text/event-stream' : 'application/json',
          ...(body && { 'Content-Type': 'application/json' }),
          ...(key && { 'Idempotency-Key': key }),
        },
        redirect: 'error',
        signal: combined,
        body: body && JSON.stringify(body),
      })
      if (Array.isArray(expected) ? !expected.includes(response.status) : response.status !== expected) {
        const error = await response.json().catch(() => null)
        throw failure(response.status, error?.error?.code)
      }
      const type = response.headers.get('content-type')?.split(';')[0].trim()
      if (response.headers.get('x-peri-swarm-contract') !== '1' ||
          type !== (stream ? 'text/event-stream' : 'application/json')) {
        await response.body?.cancel()
        throw protocolError()
      }
      if (stream) {
        if (!response.body) throw protocolError()
        return response.body
      }
      return await response.json().catch((error) => {
        if (error instanceof SyntaxError) throw protocolError(error)
        throw error
      })
    } catch (error) {
      if (error instanceof HttpError) throw error
      signal?.throwIfAborted()
      const message = timer.signal.aborted ? 'Mini 响应超时，请检查历史' : '无法连接本机 Mini，请检查服务状态'
      throw new HttpError(502, message, undefined, { cause: error })
    } finally {
      clearTimeout(deadline)
    }
  }

  async function list({ cursor } = {}) {
    if (cursor) path(cursor)
    const query = new URLSearchParams({ 'metadata[nsh_workspace]': workspace, order: 'desc', limit: '50' })
    if (cursor) query.set('after', cursor)
    const page = await call(sessions + '?' + query)
    if (!Array.isArray(page?.data)) throw protocolError()
    const rows = page.data.map((value) => {
      const row = scoped(value, value.id)
      return {
        sessionId: row.id,
        title: row.metadata.nsh_title || '新会话',
        updatedAt: new Date(row.last_active_at * 1000).toISOString(),
      }
    })
    const nextCursor = rows.at(-1)?.sessionId
    if (page.has_more && (!nextCursor || nextCursor === cursor)) throw protocolError()
    return { sessions: rows, ...(page.has_more && { nextCursor }) }
  }

  async function get(id, signal) {
    return scoped(await call(path(id), { signal }), id)
  }

  async function prepare(sessionId, title, model, { signal, creationId } = {}) {
    let row
    if (sessionId) {
      if (model || title || creationId !== undefined) throw new HttpError(400, '已有会话不能更换创建参数')
      row = await get(sessionId, signal)
    } else {
      // Mini orders list pages by logical ID. A time-ordered prefix keeps
      // recently created sessions discoverable on the first page.
      if (creationId !== undefined && !/^\d{13}-[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(creationId)) {
        throw new HttpError(400, '请检查会话创建标识')
      }
      const logicalId = prefix + (creationId ?? (Date.now() + '-' + randomUUID()))
      const name = Array.from(title?.trim().replace(/\s+/g, ' ') ?? '').slice(0, 48).join('')
      const body = {
        logicalId,
        environment: { type: 'none' },
        metadata: { nsh_workspace: workspace, ...(name && { nsh_title: name }) },
        ...(model && { agent: { model } }),
      }
      // Mini attaches with HTTP 200 when a prior create committed but its reply was lost.
      row = scoped(await call(sessions, { body, signal, expected: creationId ? [201, 200] : 201 }), logicalId)
      if ((row.metadata.nsh_title ?? '') !== name || (model && row.agent?.model !== model)) {
        throw new HttpError(409, '会话创建参数不匹配，请重新打开会话')
      }
    }
    return { sessionId: row.id, ...(row.agent?.model && { model: row.agent.model }) }
  }

  async function* pages(id, resource, signal, after, order = 'asc', limit = 500) {
    // Mini caps both resources at 500. Older multi-frame items also have a
    // separate raw-row budget. Reduce the page once at the same cursor.
    const query = new URLSearchParams({ order, limit: String(limit) })
    const seen = new Set(after == null ? [] : [String(after)])
    for (;;) {
      signal?.throwIfAborted()
      if (after != null) query.set('after', String(after))
      let page
      try {
        page = await call(path(id) + '/' + resource + '?' + query, { signal })
      } catch (error) {
        if (resource !== 'items' || error.code !== 'ITEMS_SCAN_LIMIT' || query.get('limit') !== String(limit)) throw error
        query.set('limit', String(Math.min(100, Math.ceil(limit / 2))))
        continue
      }
      if (!Array.isArray(page?.data) || typeof page.has_more !== 'boolean') throw protocolError()
      if (resource === 'items' && page.logicalId !== id) throw protocolError()
      if (resource === 'turns' && page.data.some((turn) => turn.session_id !== id)) throw protocolError()
      if (page.has_more) {
        after = page.nextCursor
        if (after == null || seen.has(String(after))) throw protocolError()
        seen.add(String(after))
      }
      yield page
      if (!page.has_more) return
    }
  }

  async function turn(id, turnId, signal) {
    if (!/^turn_input_[a-fA-F0-9-]{36}$/.test(turnId)) throw protocolError()
    const row = await call(path(id) + '/turns/' + turnId, { signal })
    if (row?.id !== turnId || row.session_id !== id) throw protocolError()
    return row
  }

  return {
    list, get, prepare, pages, turn,
    post(id, event, key, signal) {
      return call(path(id) + '/events', { body: { events: [event] }, expected: 202, signal, key })
    },
    stream(id, signal, after) {
      const cursor = after == null ? '' : '?afterSeq=' + after
      return call(path(id) + '/events' + cursor, { stream: true, signal })
    },
    close() { closed.abort() },
  }
}
