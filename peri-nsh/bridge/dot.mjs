import { randomBytes } from 'node:crypto'
import { mkdir, open, readFile, rename, rm, stat, writeFile } from 'node:fs/promises'
import { homedir } from 'node:os'
import { dirname, isAbsolute, join } from 'node:path'
import { HttpError } from './http-input.mjs'

// Only the dot session id per working directory is stored here. Conversation
// text, tool output and titles stay in Peri, never in this file.
const VERSION = 1
const MAX_ID = 512
const LOCK_WAIT = 3000
const LOCK_STALE = 10_000

export function defaultConfigFile(env = process.env, home = homedir()) {
  const base =
    env.XDG_CONFIG_HOME && isAbsolute(env.XDG_CONFIG_HOME)
      ? env.XDG_CONFIG_HOME
      : join(home, '.config')
  return join(base, 'peri-nsh', 'workspaces.json')
}

function configError(file, reason) {
  return new HttpError(500, 'dot 配置文件不可用，未做任何修改：' + file + '（' + reason + '）')
}

function empty() {
  return { version: VERSION, workspaces: {} }
}

function validate(data, file) {
  const broken = (reason) => {
    throw configError(file, reason)
  }
  if (!data || typeof data !== 'object' || Array.isArray(data)) broken('顶层应为对象')
  if (data.version !== VERSION) broken('version 应为 ' + VERSION)
  const workspaces = data.workspaces
  if (!workspaces || typeof workspaces !== 'object' || Array.isArray(workspaces)) broken('workspaces 应为对象')
  for (const [cwd, entry] of Object.entries(workspaces)) {
    if (!cwd || !entry || typeof entry !== 'object' || Array.isArray(entry)) broken('workspace 条目应为对象')
    if (
      typeof entry.dotSessionId !== 'string' ||
      !entry.dotSessionId.trim() ||
      entry.dotSessionId.length > MAX_ID
    ) {
      broken('dotSessionId 应为非空字符串')
    }
  }
  return data
}

export async function readConfig(file) {
  let text
  try {
    text = await readFile(file, 'utf8')
  } catch (error) {
    if (error.code === 'ENOENT') return empty()
    throw configError(file, error.message)
  }
  let data
  try {
    data = JSON.parse(text)
  } catch {
    throw configError(file, '不是有效的 JSON')
  }
  return validate(data, file)
}

async function writeAtomic(file, data) {
  await mkdir(dirname(file), { recursive: true, mode: 0o700 })
  const temp = file + '.' + process.pid + '.' + randomBytes(6).toString('hex') + '.tmp'
  try {
    await writeFile(temp, JSON.stringify(data, null, 2) + '\n', { flag: 'wx', mode: 0o600 })
    await rename(temp, file)
  } catch (error) {
    await rm(temp, { force: true }).catch(() => {})
    throw error
  }
}

// Two cwd entries must survive concurrent writes. The lock covers only the
// read-merge-write window; rename keeps readers from seeing a partial file.
async function update(file, mutate) {
  await mkdir(dirname(file), { recursive: true, mode: 0o700 })
  const lock = file + '.lock'
  const deadline = Date.now() + LOCK_WAIT
  let handle
  for (;;) {
    try {
      handle = await open(lock, 'wx', 0o600)
      await handle.close()
      break
    } catch (error) {
      if (error.code !== 'EEXIST') throw configError(file, error.message)
      try {
        const info = await stat(lock)
        if (Date.now() - info.mtimeMs > LOCK_STALE) {
          await rm(lock, { force: true })
          continue
        }
      } catch (statError) {
        if (statError.code !== 'ENOENT') throw configError(file, statError.message)
      }
      if (Date.now() >= deadline) throw configError(file, '等待写入锁超时')
      await new Promise((resolve) => setTimeout(resolve, 15))
    }
  }
  try {
    const data = await readConfig(file)
    mutate(data)
    await writeAtomic(file, data)
  } catch (error) {
    if (error instanceof HttpError) throw error
    throw configError(file, error.message)
  } finally {
    await rm(lock, { force: true }).catch(() => {})
  }
}

export async function saveDotSession(file, cwd, sessionId) {
  await update(file, (data) => {
    data.workspaces[cwd] = { ...data.workspaces[cwd], dotSessionId: sessionId }
  })
}

// Peri reports a deleted session from session/load as -32010 with
// "session not found"; older hosts use -32001. Neither is retried.
const stale = (error) =>
  error?.code === 'PERI_SCOPE' ||
  (error?.code === 'PERI_RPC' &&
    (error?.reason === 'session_not_found' ||
      error?.rpcCode === -32001 ||
      /session not found/i.test(error?.message ?? '')))

// Resolve one dot session per cwd. Concurrent opens share the same task so a
// second window cannot create a second Peri session.
export function createDot({ cwd, transport, file }) {
  let task
  async function resolve() {
    const config = await readConfig(file)
    const saved = config.workspaces[cwd]?.dotSessionId
    if (saved) {
      try {
        const prepared = transport.restore
          ? await transport.restore(saved)
          : await transport.prepare(saved)
        return { sessionId: prepared.sessionId, recovered: false }
      } catch (error) {
        if (!stale(error)) throw error
        // The old Peri session is left untouched; only the local pointer moves.
      }
    }
    const created = await transport.prepare()
    try {
      await saveDotSession(file, cwd, created.sessionId)
    } catch (error) {
      throw new HttpError(
        500,
        'dot 会话已创建，但配置未保存：' + file + '（' + error.message + '）',
      )
    }
    return { sessionId: created.sessionId, recovered: Boolean(saved) }
  }
  return {
    async saved() {
      const config = await readConfig(file)
      return config.workspaces[cwd]?.dotSessionId ?? ''
    },
    // Used by prepare/load to recognize the trusted dot id. A broken config
    // stays silent here; opening dot reports it without blocking other sessions.
    async matches(id) {
      if (!id) return false
      try {
        const config = await readConfig(file)
        return config.workspaces[cwd]?.dotSessionId === id
      } catch {
        return false
      }
    },
    get() {
      task ??= resolve().finally(() => {
        task = undefined
      })
      return task
    },
  }
}
