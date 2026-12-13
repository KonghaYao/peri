import { createHmac, randomBytes, timingSafeEqual } from 'node:crypto'
import { protocolError } from './agents.mjs'
import { HttpError } from './http-input.mjs'
import { isActive, projectTurn } from './projection.mjs'

const pageSize = 64
const cacheBudget = 16 * 1024 * 1024
const cacheSessions = 4
const cacheTTL = 60_000
const sessionPending = (session) => session.status === 'in_progress' || session.status === 'requires_action'
const activeTurn = (page) => page.groups.find((group) => group.active)?.turn

// Cursors are valid only for this bridge and session. Both upstream cursors are
// exclusive: use the opener for an older page and the last item for a newer one.
function cursors() {
  const key = randomBytes(32)
  const mac = (id, payload) => createHmac('sha256', key).update(id).update('\0').update(payload).digest('base64url')
  function encode(id, order, group) {
    const item = order === 'desc' ? group.first : group.last
    if (!item?.startsWith('itim_')) throw protocolError()
    const payload = Buffer.from(JSON.stringify({ order, item, turn: group.turn })).toString('base64url')
    return payload + '.' + mac(id, payload)
  }
  function decode(id, cursor) {
    if (cursor === undefined) return { order: 'desc' }
    const [payload, signature, extra] = cursor.split('.')
    const expected = Buffer.from(mac(id, payload))
    const actual = Buffer.from(signature ?? '')
    if (extra !== undefined || expected.length !== actual.length || !timingSafeEqual(expected, actual)) {
      throw new HttpError(400, '无效的历史位置，请重新打开会话')
    }
    return JSON.parse(Buffer.from(payload, 'base64url').toString())
  }
  return { encode, decode }
}

// An upstream page may end halfway through a tool call, or between messages of
// a single turn. Hold that last group until a different turn proves it complete.
// The load path stops after the first batch. Only a very wide turn needs more
// than one upstream page. Full searches and exports continue the same iterator.
async function* batches(client, id, signal, { order = 'asc', item } = {}, limit = 500) {
  let pending
  for await (const page of client.pages(id, 'items', signal, item, order, limit)) {
    const ready = []
    for (const row of page.data) {
      if (!row.turn_id) throw protocolError()
      if (pending?.id !== row.turn_id) {
        if (pending) ready.push(pending)
        pending = { id: row.turn_id, items: [] }
      }
      pending.items.push(row)
    }
    if (!page.has_more && pending) ready.push(pending)
    if (ready.length) yield { ready, more: page.has_more }
  }
}

// Join metadata lazily. A long scan keeps a page of lookahead, never a second
// session-sized array. Items use seq ordering, turns use (created_at, id), so
// a timestamp tie can require a targeted lookup outside this metadata page.
function projector(client, id, signal, cursor) {
  const limit = cursor ? pageSize : 500
  const pages = client.pages(id, 'turns', signal, cursor?.turn, cursor?.order, limit)
  const turns = new Map()
  return async function project(groups) {
    if (groups.some((group) => !turns.has(group.id))) {
      const page = await pages.next()
      if (!page.done) {
        for (const turn of page.value.data) turns.set(turn.id, turn)
      }
    }
    const result = []
    for (const group of groups) {
      const turn = turns.get(group.id) ?? await client.turn(id, group.id, signal)
      turns.delete(group.id)
      result.push({
        first: group.items[0].id,
        last: group.items.at(-1).id,
        turn: turn.id,
        active: isActive(turn),
        messages: projectTurn(group.items, turn),
      })
    }
    while (turns.size > limit) turns.delete(turns.keys().next().value)
    return result
  }
}

async function windowOf(client, id, signal, cursor) {
  const backwards = cursor.order === 'desc'
  for await (const { ready, more } of batches(client, id, signal, cursor, pageSize + 1)) {
    // Even after a very wide turn, keep the rest of this view bounded.
    let count = 0
    let end = 0
    for (const group of ready) {
      count += group.items.length
      if (count > pageSize && end) break
      end++
    }
    const selected = ready.slice(0, end)
    if (backwards) {
      selected.reverse()
      for (const group of selected) group.items.reverse()
    }
    const project = projector(client, id, signal, cursor)
    const clipped = more || end < ready.length
    return {
      groups: await project(selected),
      older: backwards ? clipped : true,
      newer: backwards ? Boolean(cursor.item) : clipped,
    }
  }
  return { groups: [] }
}

function searchable(message) {
  const fields = [message.text, message.thought]
  for (const step of message.plan ?? []) fields.push(step.content)
  for (const tool of message.tools ?? []) {
    const input = tool.inputTruncated ? tool.rawInput.preview : JSON.stringify(tool.rawInput)
    fields.push(tool.name, tool.title, tool.output, input)
    for (const step of tool.todos ?? []) fields.push(step.content)
    for (const location of tool.locations ?? []) fields.push(location.path)
  }
  return fields.filter(Boolean).join('\n').toLowerCase()
}

// The message projection deliberately clips large tool I/O. Index its official
// fields separately on the server, keeping the prefix too for hits straddling
// the cutoff. Never search raw gateway rows or an active turn's hidden output.
function indexTurn(group, items) {
  group.terms = group.messages.map(searchable)
  const tools = group.messages.at(-1)?.tools
  if (!tools?.some((tool) => tool.inputTruncated || tool.outputTruncated)) return
  const byId = new Map(tools.map((tool) => [tool.id, tool]))
  group.details = []
  for (const item of items) {
    const tool = byId.get(item.call_id)
    let value
    if (item.type === 'function_call' && tool?.inputTruncated) value = item.arguments
    if (item.type === 'function_call_output' && tool?.outputTruncated) value = item.error ?? item.output
    if (value == null) continue
    const text = typeof value === 'string' ? value : JSON.stringify(value)
    group.details.push({ text, lower: text.toLowerCase() })
  }
}

function matches(group, j, term) {
  return group.terms[j].includes(term) ||
    (j === group.terms.length - 1 && group.details?.some((field) => field.lower.includes(term)))
}

function excerptOf(group, j, term) {
  if (!group.details || j !== group.terms.length - 1 || group.terms[j].includes(term)) return
  for (const { text, lower } of group.details) {
    let offset = lower.indexOf(term)
    if (offset < 0) continue
    // Some letters expand when lowercased. Translate back to the original
    // UTF-16 position before cutting a plain-text excerpt.
    if (lower.length !== text.length) {
      let original = 0
      let folded = 0
      for (const character of text) {
        folded += character.toLowerCase().length
        if (folded > offset) break
        original += character.length
      }
      offset = original
    }
    const before = Math.max(0, Math.floor((178 - term.length) / 2))
    let start = Math.max(0, Math.min(offset - before, text.length - 178))
    let end = Math.min(text.length, start + 178)
    if (/[\uDC00-\uDFFF]/.test(text[start])) start++
    if (/[\uD800-\uDBFF]/.test(text[end - 1])) end--
    return (start ? '…' : '') + text.slice(start, end) + (end < text.length ? '…' : '')
  }
}

async function* transcript(client, id, signal, search = false) {
  const project = projector(client, id, signal)
  for await (const { ready } of batches(client, id, signal)) {
    const groups = await project(ready)
    if (search) groups.forEach((group, i) => indexTurn(group, ready[i].items))
    yield groups
  }
}

// Retain projected messages only. Bound the LRU by session count and estimated
// UTF-16 storage, and expire even if the bridge sits idle with no later reads.
function searchCache() {
  const cache = new Map()
  let size = 0
  function remove(id) {
    const entry = cache.get(id)
    if (!entry) return
    clearTimeout(entry.timer)
    size -= entry.bytes
    cache.delete(id)
  }
  function revision(session) {
    if (session.status === 'idle' && Number.isSafeInteger(session.lastItemSeq)) {
      return session.lastItemSeq + '/' + session.last_active_at
    }
  }
  return {
    get(session) {
      const entry = cache.get(session.id)
      if (!entry) return
      if (revision(session) !== entry.version) return remove(session.id)
      cache.delete(session.id)
      cache.set(session.id, entry)
      return entry
    },
    put(session, groups, bytes) {
      const version = revision(session)
      if (!version || bytes > cacheBudget || groups.some((group) => group.active)) return
      remove(session.id)
      while (cache.size >= cacheSessions || size + bytes > cacheBudget) remove(cache.keys().next().value)
      const timer = setTimeout(remove, cacheTTL, session.id).unref()
      const entry = { version, groups, bytes, timer }
      cache.set(session.id, entry)
      size += bytes
      return entry
    },
    clear() {
      for (const id of cache.keys()) remove(id)
    },
  }
}

// Hits are messages, not individual occurrences. Keep exactly one pair of
// offsets per matching message for the latest query. Next/previous then only
// visits the result window, independent of the number of earlier matches.
function indexedHit(entry, term, index) {
  const { groups } = entry
  if (entry.term !== term) {
    const count = groups.reduce((sum, group) => sum + group.messages.length, 0)
    const offsets = new Uint32Array(count * 2)
    let total = 0
    for (let i = 0; i < groups.length; i++) {
      for (let j = 0; j < groups[i].terms.length; j++) {
        if (!matches(groups[i], j, term)) continue
        offsets[total * 2] = i
        offsets[total * 2 + 1] = j
        total++
      }
    }
    Object.assign(entry, { term, total, offsets })
  }
  const { total, offsets } = entry
  if (!total) return { groups: [], total, index: 0, focus: -1 }
  index %= total
  return around(groups, { i: offsets[index * 2], j: offsets[index * 2 + 1] }, total, index, term)
}

async function locate(source, term, index) {
  let total = 0
  let target
  let older = false
  let newer = false
  const groups = []
  for await (const { groups: batch, cached } of source) {
    if (cached) return indexedHit(cached, term, index)
    for (const group of batch) {
      for (let j = 0; j < group.terms.length; j++) {
        if (!matches(group, j, term)) continue
        if (total === index) target = { i: groups.length, j }
        total++
      }
      // On an over-budget scan keep at most one page on each side of the
      // target, while still counting every later hit.
      if (!target || groups.length < target.i + pageSize) groups.push(group)
      else newer = true
      if (!target && groups.length > pageSize) {
        groups.shift()
        older = true
      }
    }
  }
  if (!target) return { groups: [], total, index: 0, focus: -1 }
  return around(groups, target, total, index, term, older, newer)
}

// Keep the focused turn intact and add neighbours on both sides, including
// near the first and last match.
function around(groups, target, total, index, term, older = false, newer = false) {
  const excerpt = excerptOf(groups[target.i], target.j, term)
  let start = target.i
  let end = start + 1
  let focus = target.j
  let count = groups[start].messages.length
  while (count < pageSize) {
    let moved = false
    if (start && count + groups[start - 1].messages.length <= pageSize) {
      const added = groups[--start].messages.length
      count += added
      focus += added
      moved = true
    }
    if (end < groups.length && count + groups[end].messages.length <= pageSize) {
      count += groups[end++].messages.length
      moved = true
    }
    if (!moved) break
  }
  return { groups: groups.slice(start, end), older: older || start > 0, newer: newer || end < groups.length,
    total, index, focus, ...(excerpt && { excerpt }) }
}

export function createHistory(client) {
  const cache = searchCache()
  const cursor = cursors()

  function view(session, page, turnId = activeTurn(page)) {
    const { groups, older, newer, ...extra } = page
    const sessionId = session.id
    // An older or filtered page may not contain the live turn at all.
    let status = sessionPending(session) ? 'idle' : session.status
    if (turnId) status = session.status === 'requires_action' ? 'requires_action' : 'in_progress'
    return {
      sessionId, status, messages: groups.flatMap((group) => group.messages), ...extra,
      ...(turnId && { turnId }),
      ...(session.agent?.model && { model: session.agent.model }),
      ...(older && { older: cursor.encode(sessionId, 'desc', groups[0]) }),
      ...(newer && { newer: cursor.encode(sessionId, 'asc', groups.at(-1)) }),
    }
  }

  async function* indexFor(session, signal) {
    const cached = cache.get(session)
    if (cached) {
      yield { groups: cached.groups, cached }
      return
    }
    let groups = []
    // Reserve space for the longest query and a pair of Uint32 hit offsets
    // per message in addition to the projected content and group overhead.
    let bytes = 4096 * 2
    for await (const batch of transcript(client, session.id, signal, true)) {
      for (const group of batch) {
        groups.push(group)
        if (bytes <= cacheBudget) bytes += JSON.stringify(group).length * 2 + 384 + group.messages.length * 8
      }
      signal?.throwIfAborted()
      if (bytes > cacheBudget) {
        // Continue in streaming mode. Do not build an unbounded cache
        // candidate only to discard it at the end of the request.
        yield { groups }
        groups = []
      }
    }
    signal?.throwIfAborted()
    const entry = cache.put(session, groups, bytes)
    if (groups.length) yield { groups, cached: entry }
  }

  return {
    async load(id, options = {}, signal) {
      const start = cursor.decode(id, options.cursor)
      let session = await client.get(id, signal)
      let page = await windowOf(client, id, signal, start)
      if (sessionPending(session) && !page.newer && !activeTurn(page)) {
        // Items precede turn metadata. If the turn just ended, the original
        // tail may lack its final output. Refresh both snapshots once.
        session = await client.get(id, signal)
        page = await windowOf(client, id, signal, start)
        if (!start.item && sessionPending(session) && !activeTurn(page)) {
          // A truncated opener is only present in the raw log. Resume using
          // the actual live turn, never the last displayed (terminal) one.
          const latest = await client.pages(id, 'turns', signal, undefined, 'desc', pageSize).next()
          return view(session, page, latest.value?.data.find(isActive)?.id)
        }
      }
      return view(session, page)
    },
    async search(id, { query, index }, signal) {
      const session = await client.get(id, signal)
      const term = query.trim().toLowerCase()
      let result = await locate(indexFor(session, signal), term, index)
      if (result.total && result.focus === -1) {
        result = await locate(indexFor(session, signal), term, index % result.total)
      }
      return view(session, result)
    },
    async contains(id, { query }, signal) {
      const session = await client.get(id, signal)
      const term = query.trim().toLowerCase()
      for await (const { groups } of indexFor(session, signal)) {
        if (groups.some((group) => group.terms.some((_, j) => matches(group, j, term)))) {
          return { sessionId: id, matched: true }
        }
      }
      return { sessionId: id, matched: false }
    },
    async export(id, options, signal) {
      await client.get(id, signal)
      const messages = []
      for await (const batch of transcript(client, id, signal)) {
        for (const group of batch) {
          for (const message of group.messages) messages.push(message)
        }
      }
      return { sessionId: id, messages }
    },
    clear: cache.clear,
  }
}
