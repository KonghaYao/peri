import { realpath, stat } from 'node:fs/promises'
import { createReadStream } from 'node:fs'
import { extname, isAbsolute, relative, resolve, sep } from 'node:path'
import { pipeline } from 'node:stream/promises'
import { HttpError } from './http-input.mjs'

const types = new Map(
  Object.entries({
    '.html': 'text/html; charset=utf-8',
    '.css': 'text/css; charset=utf-8',
    '.js': 'text/javascript; charset=utf-8',
    '.wasm': 'application/wasm',
    '.bin': 'application/octet-stream',
    '.webmanifest': 'application/manifest+json',
    '.woff2': 'font/woff2',
    '.woff': 'font/woff',
    '.ttf': 'font/ttf',
    '.otf': 'font/otf',
    '.svg': 'image/svg+xml',
    '.png': 'image/png',
    '.webp': 'image/webp',
    '.jpg': 'image/jpeg',
    '.jpeg': 'image/jpeg',
    '.ico': 'image/x-icon',
    '.txt': 'text/plain; charset=utf-8',
  }),
)

const policy = [
  "default-src 'none'",
  "script-src 'self' 'wasm-unsafe-eval'",
  "style-src 'self' 'unsafe-inline'",
  "connect-src 'self' blob: data:",
  "worker-src 'self' blob:",
  "img-src 'self' data: blob:",
  "media-src 'self' data: blob:",
  "font-src 'self' data: blob:",
  "manifest-src 'self'",
  "frame-ancestors 'none'",
  "object-src 'none'",
  "base-uri 'none'",
  "form-action 'none'",
].join('; ')

export async function staticFile(req, res, dist) {
  if (req.method !== 'HEAD' && req.method !== 'GET') throw new HttpError(405, '仅支持 GET 或 HEAD')
  let name
  try {
    name = decodeURIComponent(req.url.split('?')[0].slice(1)) || 'index.html'
  } catch {
    throw new HttpError(400, '无效路径')
  }
  const missing = new HttpError(
    404,
    name === 'index.html'
      ? '未找到网页构建产物，请运行 nsh package --target web 或检查 --dist'
      : '找不到文件',
  )
  const type = types.get(extname(name))
  if (
    !type ||
    !req.url.startsWith('/') ||
    /[:\\\x00-\x1f]/.test(name) ||
    name.split('/').some((part) => !part || part.startsWith('.'))
  )
    throw missing

  let file, info
  try {
    const root = await realpath(dist)
    file = await realpath(resolve(root, name))
    const rel = relative(root, file)
    if (!rel || isAbsolute(rel) || rel.split(sep).some((part) => part.startsWith('.'))) throw missing
    info = await stat(file)
    if (!info.isFile()) throw missing
  } catch (error) {
    if (error === missing || ['ENOENT', 'ENOTDIR'].includes(error.code)) throw missing
    throw new HttpError(500, '无法读取网页构建产物，请检查文件权限和存储状态', undefined, { cause: error })
  }

  res.writeHead(200, {
    'Content-Type': type,
    'Content-Length': info.size,
    'Content-Security-Policy': policy,
    'Cross-Origin-Opener-Policy': 'same-origin',
    'Cache-Control': 'no-cache',
  })
  if (req.method === 'HEAD') res.end()
  else await pipeline(createReadStream(file), res)
}
