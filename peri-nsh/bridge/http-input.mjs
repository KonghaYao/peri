import { timingSafeEqual } from 'node:crypto'
import { fitsInput } from './input-size.mjs'

export class HttpError extends Error {
  constructor(status, message, code, options) {
    super(message, options)
    this.status = status
    this.code = code
  }
}

export function messageOf(error) {
  return String(error?.message || 'Peri 请求失败')
    .replace(/Bearer\s+\S+/gi, 'Bearer [redacted]')
    .slice(0, 1024)
}

// Only expose error codes with a defined client recovery path.
export function errorBody(error) {
  const result = { error: messageOf(error) }
  if (['PERI_SCOPE', 'PERI_SESSION', 'INPUT_REJECTED', 'TURN_FAILED'].includes(error?.code)) result.code = error.code
  return result
}

// Origin protects against other pages, never against other local users.
export function authorize(req, origin, pairingCode, instanceId, webSession) {
  const h = req.headers
  if (req.method !== 'POST') throw new HttpError(405, '此接口仅支持 POST')
  for (const name of ['origin', 'content-type', 'x-peri-client', 'x-peri-instance', 'authorization', 'idempotency-key']) {
    if (req.headersDistinct[name]?.length > 1) throw new HttpError(400, '重复的请求头')
  }
  const client = h['x-peri-client']
  if (h.origin !== undefined) {
    if (
      h.origin !== origin ||
      client !== 'nsh-1' ||
      (h['sec-fetch-site'] && h['sec-fetch-site'] !== 'same-origin')
    ) {
      throw new HttpError(403, '请从本地 Peri 工作台发起请求')
    }
  }
  const provided = Buffer.from(h.authorization || '')
  function matches(secret) {
    if (!secret) return false
    const expected = Buffer.from('Bearer ' + secret)
    return provided.length === expected.length && timingSafeEqual(provided, expected)
  }
  if (!matches(pairingCode) && !(h.origin === origin && matches(webSession))) {
    throw new HttpError(401, '请核对本次启动时终端显示的配对码')
  }
  // A workspace can change at the same loopback address after a restart.
  // Reject stale clients before reading the prompt or reserving a turn.
  const requested = h['x-peri-instance']
  if (req.url !== '/api/info' && requested !== instanceId) {
    throw new HttpError(409, '本机服务已变化，请重新连接 Peri 并确认工作目录')
  }
  if (h['content-encoding'] || !/^application\/json(?:\s*;\s*charset=utf-8)?$/i.test(h['content-type'])) {
    throw new HttpError(415, '请求体应为 UTF-8 JSON')
  }
}

export async function readBody(req, limit) {
  const tooLarge = new HttpError(413, '请求过大，请减少附件或文本')
  if (Number(req.headers['content-length']) > limit) throw tooLarge
  const parts = []
  let size = 0
  for await (const chunk of req.iterator({ destroyOnReturn: false })) {
    size += chunk.length
    if (size > limit) throw tooLarge
    parts.push(chunk)
  }
  let body
  try {
    body = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(Buffer.concat(parts, size)))
  } catch {
    throw new HttpError(400, '请求体不是有效的 UTF-8 JSON')
  }
  return body
}

function fields(value, allowed) {
  if (
    value === null ||
    typeof value !== 'object' ||
    Array.isArray(value) ||
    Object.keys(value).some((name) => !allowed.includes(name))
  ) {
    throw new HttpError(400, '请求字段不正确')
  }
}

function id(value, key, max = 512) {
  if (typeof value !== 'string' || !value.trim() || value.length > max || /[\u0000-\u001f]/.test(value)) {
    throw new HttpError(400, '请检查 ' + key)
  }
}

const schemas = new Map([
  ['info', []],
  ['desktop', []],
  ['tools', ['sessionId']],
  ['list', ['cursor']],
  ['load', ['sessionId', 'cursor']],
  ['search', ['sessionId', 'query', 'index']],
  ['contains', ['sessionId', 'query']],
  ['export', ['sessionId']],
  ['prepare', ['sessionId', 'title', 'model']],
  ['dot', []],
  ['send', ['turnId', 'sessionId', 'text']],
  ['resume', ['turnId', 'sessionId']],
  ['cancel', ['turnId']],
  ['permission', ['turnId', 'requestId', 'optionId']],
  ['answer', ['turnId', 'requestId', 'action', 'content']],
])

function answer({ action, content }) {
  if (!['accept', 'decline', 'cancel'].includes(action)) throw new HttpError(400, '请检查回答动作')
  if (content === undefined && action !== 'accept') return
  if (action !== 'accept' || !content || typeof content !== 'object' || Array.isArray(content)) {
    throw new HttpError(400, '请检查回答内容')
  }
  for (const [name, value] of Object.entries(content)) {
    id(name, '问题标识')
    if (['__proto__', 'constructor', 'prototype'].includes(name) ||
        !(typeof value === 'string' || (Array.isArray(value) && value.every((v) => typeof v === 'string')))) {
      throw new HttpError(400, '请检查回答内容')
    }
  }
}

export function validate(method, body) {
  const allowed = schemas.get(method)
  if (!allowed) throw new HttpError(404, '未知接口')
  fields(body, allowed)
  if (allowed.includes('turnId')) {
    id(body.turnId, 'turnId', 128)
    if (!/^[a-zA-Z0-9_-]+$/.test(body.turnId)) throw new HttpError(400, '请检查 turnId')
  }
  if (allowed.includes('requestId')) id(body.requestId, 'requestId')
  if (allowed.includes('sessionId') && (method !== 'prepare' || 'sessionId' in body)) id(body.sessionId, 'sessionId')
  switch (method) {
    case 'list':
      if ('cursor' in body) id(body.cursor, 'cursor', 8192)
      break
    case 'load':
      if ('cursor' in body) id(body.cursor, 'cursor', 2048)
      break
    case 'search':
    case 'contains':
      if (typeof body.query !== 'string' || !body.query.trim() || body.query.length > 4096) {
        throw new HttpError(400, '请输入 1 到 4096 个字符的搜索内容')
      }
      if (method === 'search' && (!Number.isSafeInteger(body.index) || body.index < 0)) {
        throw new HttpError(400, '请检查搜索位置')
      }
      break
    case 'prepare':
      if ('sessionId' in body && ('title' in body || 'model' in body)) {
        throw new HttpError(400, '仅在新建会话时指定标题和模型')
      }
      if ('title' in body) id(body.title, 'title', 128)
      if ('model' in body) {
        id(body.model, 'model')
        if (Buffer.byteLength(body.model) > 256) throw new HttpError(400, '模型 ID 超过 256 字节')
      }
      break
    case 'send':
      if (typeof body.text !== 'string' || !body.text.trim()) throw new HttpError(400, '请输入消息')
      if (!fitsInput(body.text)) throw new HttpError(413, '消息编码后超过 1 MiB，请精简内容')
      break
    case 'permission':
      if (!['approve', 'deny'].includes(body.optionId)) throw new HttpError(400, '请检查审批选项')
      break
    case 'answer':
      answer(body)
      break
  }
}
