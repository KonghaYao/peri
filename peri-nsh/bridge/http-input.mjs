import { timingSafeEqual } from 'node:crypto'
import { pluginScope } from './plugins.mjs'

export class HttpError extends Error {
  constructor(status, message) {
    super(message)
    this.status = status
  }
}

export function messageOf(error) {
  return String(error?.message || 'Peri 请求失败').slice(0, 1024)
}

// Only expose error codes with a defined client recovery path.
export function errorBody(error) {
  const result = { error: messageOf(error) }
  if (['PERI_FORK_REQUIRED', 'PERI_SCOPE', 'PERI_SESSION'].includes(error?.code)) result.code = error.code
  return result
}

// The web app is served by this origin. The plain native HTTP client has
// no browser Origin and must prove possession of the startup pairing code.
export function authorize(req, origin, pairingCode, instanceId) {
  const h = req.headers
  if (req.method !== 'POST') throw new HttpError(405, '此接口仅支持 POST')
  for (const name of ['origin', 'content-type', 'x-peri-client', 'x-peri-instance', 'authorization']) {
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
  } else {
    const provided = Buffer.from(h.authorization || '')
    const expected = Buffer.from('Bearer ' + pairingCode)
    if (provided.length !== expected.length || !timingSafeEqual(provided, expected)) {
      throw new HttpError(401, '请核对本次启动时终端显示的桌面配对码')
    }
  }
  // A workspace can change at the same loopback address after a restart.
  // Reject stale clients before reading the prompt or reserving an ACP action.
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

function sendFields(body) {
  for (const key of ['sessionId', 'model', 'effort']) {
    if (key in body) id(body[key], key)
  }
  if (typeof body.text !== 'string' || (!body.text.trim() && !body.images?.length)) {
    throw new HttpError(400, '请输入消息或添加图片')
  }
  if ('pluginIds' in body) {
    if (!Array.isArray(body.pluginIds) || body.pluginIds.length > 64) {
      throw new HttpError(400, '插件列表不正确')
    }
    for (const plugin of body.pluginIds) id(plugin, 'pluginIds')
  }
  if ('images' in body) {
    if (!Array.isArray(body.images) || body.images.length > 8) {
      throw new HttpError(400, '最多发送 8 张图片')
    }
    for (const image of body.images) {
      fields(image, ['mimeType', 'data'])
      if (
        !['image/png', 'image/jpeg', 'image/webp', 'image/gif'].includes(image.mimeType) ||
        typeof image.data !== 'string' ||
        !image.data ||
        image.data.length % 4 !== 0 ||
        !/^[a-zA-Z0-9+/]+={0,2}$/.test(image.data)
      ) {
        throw new HttpError(400, '图片应为 PNG、JPEG、WebP 或 GIF 的 base64 数据')
      }
    }
  }
}

const schemas = new Map([
  ['info', []],
  ['desktop', []],
  ['plugins', ['sessionId']],
  ['installations', ['sessionId']],
  ['configurePlugin', ['sessionId', 'id', 'scope', 'enabled']],
  ['list', ['cursor']],
  ['load', ['sessionId']],
  ['prepare', ['sessionId', 'allowFork']],
  ['send', ['turnId', 'sessionId', 'text', 'model', 'effort', 'images', 'pluginIds', 'allowFork']],
  ['cancel', ['turnId']],
  ['permission', ['turnId', 'requestId', 'optionId']],
])

export function validate(method, body) {
  const allowed = schemas.get(method)
  if (!allowed) throw new HttpError(404, '未知接口')
  fields(body, allowed)
  if ('allowFork' in body && typeof body.allowFork !== 'boolean') {
    throw new HttpError(400, 'allowFork 必须是布尔值')
  }
  if (allowed.includes('turnId')) id(body.turnId, 'turnId', 128)
  switch (method) {
    case 'list':
      if ('cursor' in body) id(body.cursor, 'cursor', 8192)
      break
    case 'load':
    case 'installations':
      id(body.sessionId, 'sessionId')
      break
    case 'configurePlugin':
      id(body.sessionId, 'sessionId')
      id(body.id, 'id')
      if (!pluginScope(body.scope)) throw new HttpError(400, '请指定有效的插件安装范围')
      if (typeof body.enabled !== 'boolean') throw new HttpError(400, 'enabled 必须是布尔值')
      break
    case 'plugins':
    case 'prepare':
      if ('sessionId' in body) id(body.sessionId, 'sessionId')
      break
    case 'send':
      sendFields(body)
      break
    case 'permission':
      id(body.requestId, 'requestId', 128)
      if (body.optionId !== null) id(body.optionId, 'optionId')
      break
  }
}
