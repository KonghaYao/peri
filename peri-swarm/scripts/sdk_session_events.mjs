// Stream observation and contract assertions shared by the live run and offline check.
const CONTRACT_HEADERS = { 'x-peri-swarm-expect': '1', 'OpenAI-Beta': 'agents=v1' };

const checks = [];
function check(name, condition, detail) {
  checks.push({ name, ok: Boolean(condition), ...(detail === undefined ? {} : { detail }) });
  if (!condition) throw new Error(`assertion failed: ${name}${detail ? ` (${JSON.stringify(detail)})` : ''}`);
}

// Recorded differences are observations about known gaps. They are evidence,
// not passing assertions: the script must not claim the gap is correct.
const differences = [];
function recordDifference(name, observed, note) {
  differences.push({ name, observed, note, disposition: '记录差异（不视为通过）' });
}

// A gap frame has no `type`: the gateway sends `{fromSeq, toSeq}`. A frame with
// either boundary field is a gap and must be checked on the raw stream, before
// any per-turn filtering can drop it.
function isGapFrame(event) {
  return event?.type === 'gap'
    || typeof event?.fromSeq === 'number'
    || typeof event?.toSeq === 'number';
}

function assertNoRawGap(events, label) {
  const gaps = events.filter(isGapFrame);
  check(`${label}: raw frames carried no gap event`, gaps.length === 0, {
    gapFrames: gaps,
    rawEventTypes: countFrames(events),
  });
  return gaps;
}

function rawFrameSample(events, limit = 10) {
  return events.slice(0, limit).map((event, index) => ({
    index,
    label: frameLabel(event),
    type: event?.type ?? null,
    eventId: event?.event_id ?? null,
    turnId: isOfficialEvent(event) ? officialEventTurnId(event) : null,
    seq: event?.seq ?? null,
    state: event?.state ?? null,
    fromSeq: event?.fromSeq ?? null,
    toSeq: event?.toSeq ?? null,
  }));
}

function sleep(milliseconds) {
  return new Promise((resolve) => setTimeout(resolve, milliseconds));
}

function itemLabel(item) {
  const payload = item.payload ?? {};
  if (payload.complete) return 'message:complete';
  if (payload.delta) return 'message:delta';
  return item.kind;
}

function summarizeItems(items) {
  return items.map((item) => ({
    seq: item.seq,
    itemId: item.itemId,
    kind: item.kind,
    label: itemLabel(item),
    phase: item.payload?.phase,
    text: typeof item.payload?.text === 'string' ? item.payload.text : undefined,
  }));
}

// SSE frames mix the gateway's own `item`/`turn` events with the official
// `agent.session.*` family and the official `error` frame. Classify by shape:
// official events always carry a `type`, the gateway frames do not.
function isOfficialEvent(event) {
  return typeof event?.type === 'string'
    && (event.type.startsWith('agent.session.') || event.type === 'error');
}

function isItemFrame(event) {
  return typeof event?.itemId === 'string' && typeof event?.seq === 'number';
}

function isTurnFrame(event) {
  return typeof event?.state === 'string' && typeof event?.requestId === 'string';
}

function isSessionFrame(event) {
  return event?.object === 'agent.session'
    && typeof event?.logicalId === 'string'
    && typeof event?.created === 'boolean';
}

function isHeartbeat(event) {
  return typeof event?.lastItemSeq === 'number'
    && event?.itemId === undefined
    && event?.state === undefined
    && event?.type === undefined;
}

function frameLabel(event) {
  if (isGapFrame(event)) return 'gap';
  if (isOfficialEvent(event)) return event.type;
  if (isItemFrame(event)) return 'gateway.item';
  if (isTurnFrame(event)) return `gateway.turn.${event.state}`;
  if (isSessionFrame(event)) return 'gateway.session';
  if (isHeartbeat(event)) return 'heartbeat';
  return 'unknown';
}

function countFrames(events) {
  const counts = {};
  for (const event of events) {
    const label = frameLabel(event);
    counts[label] = (counts[label] ?? 0) + 1;
  }
  return counts;
}

function officialEvents(events) {
  return events.filter(isOfficialEvent);
}

function officialTypes(events) {
  return officialEvents(events).map((event) => event.type);
}

function findOfficial(events, type) {
  return events.find((event) => event?.type === type);
}

function officialIndex(events, type) {
  return events.findIndex((event) => event?.type === type);
}

/**
 * Turn identity carried by one official frame.
 *
 * `turn.created`/`item.*`/`turn.completed` carry `turn.id` or `turn_id`.
 * `session.in_progress`/`idle`/`failed` and `error` carry only an `event_id`
 * derived from the turn id, so recover it from there.
 */
function officialEventTurnId(event) {
  if (!isOfficialEvent(event)) return null;
  // `agent.session.created` is the session identity, not a turn. Its event id
  // ends in `_session_created`, which would otherwise be misread as `_created`.
  if (event.type === 'agent.session.created') return null;
  if (typeof event.turn_id === 'string' && event.turn_id.length > 0) return event.turn_id;
  if (typeof event.turn?.id === 'string' && event.turn.id.length > 0) return event.turn.id;
  if (typeof event.event_id !== 'string') return null;
  // Check the longer `session_*` suffixes first: `evt_<turn>_session_in_progress`
  // also ends with `_in_progress`, and a greedy regex would capture `_session`.
  for (const suffix of [
    '_session_in_progress',
    '_session_failed',
    '_created',
    '_in_progress',
    '_completed',
    '_failed',
    '_idle',
    '_error',
  ]) {
    if (event.event_id.startsWith('evt_') && event.event_id.endsWith(suffix)) {
      return event.event_id.slice('evt_'.length, -suffix.length);
    }
  }
  return null;
}

/**
 * Whether one SSE frame belongs to the turn this driver just submitted.
 *
 * Explicit cursor subscriptions can replay another turn's terminal before
 * the new turn starts. Read the turn id from each frame.
 */
function eventBelongsToTurn(event, turnId, firstItemSeq) {
  if (isItemFrame(event)) {
    return typeof firstItemSeq === 'number' && event.seq >= firstItemSeq;
  }
  if (isTurnFrame(event)) return event.turnId === turnId;
  if (isOfficialEvent(event)) return officialEventTurnId(event) === turnId;
  return false;
}

function turnTerminalReached(event, turnId) {
  if (event?.type !== 'agent.session.idle' && event?.type !== 'agent.session.failed') {
    return false;
  }
  // Use the terminal frame's own derived turn identity. Scanning all collected
  // events would let a replayed terminal from the previous turn end the stream
  // before the submitted turn starts.
  return officialEventTurnId(event) === turnId;
}

function outputTextOf(item) {
  return (item?.content ?? [])
    .filter((part) => part?.type === 'output_text')
    .map((part) => part.text ?? '')
    .join('');
}

function itemText(item) {
  return (item?.content ?? []).map((part) => part?.text ?? '').join('');
}

function assistantDoneEvents(events) {
  return events.filter(
    (event) => event?.type === 'agent.session.turn.item.done' && event.item?.role === 'assistant',
  );
}

/**
 * Consume one SSE stream until `terminal(event)`.
 *
 * The iteration promise settles only after the async iterator has been closed,
 * so a later `AgentSessionCreateStream.finalResult()` observes the collected
 * events. A timeout aborts the local request and returns `outcome=timeout`
 * without claiming a terminal was observed.
 */
async function collectStream(stream, terminal, timeoutMs, onEvent) {
  const events = [];
  let error = null;
  let timer;
  let expired = false;
  const timedOut = new Promise((resolve) => {
    timer = setTimeout(() => {
      expired = true;
      resolve('timeout');
    }, timeoutMs);
  });
  try {
    const iteration = (async () => {
      try {
        for await (const event of stream) {
          // A pending SDK read can resolve after abort. Never change published evidence.
          if (expired) return 'timeout';
          events.push(event);
          onEvent?.(event, events);
          if (terminal(event, events)) return 'terminal';
        }
        return 'closed';
      } catch (streamError) {
        if (expired) return 'timeout';
        error = streamError;
        return 'error';
      }
    })();
    const outcome = await Promise.race([iteration, timedOut]);
    if (outcome === 'timeout') {
      try {
        stream.controller.abort();
      } catch {
        // best effort: the local request may already be closed
      }
    }
    return { events, outcome, error };
  } finally {
    clearTimeout(timer);
  }
}

/**
 * Bound the whole probe, including a pending HTTP request or event subscription.
 * The race also covers transports that ignore AbortSignal. Observe results only
 * on the winning path, so a late response cannot satisfy a subsequent check.
 */
async function waitForCondition(read, predicate, timeoutMs) {
  const controller = new AbortController();
  const deadline = performance.now() + timeoutMs;
  const expired = Symbol('expired');
  let timer;
  const timeout = new Promise((resolve) => {
    timer = setTimeout(() => {
      resolve(expired);
      controller.abort();
    }, timeoutMs);
  });
  try {
    while (!controller.signal.aborted && performance.now() < deadline) {
      const value = await Promise.race([read(controller.signal), timeout]);
      if (value === expired || performance.now() >= deadline) return false;
      if (predicate(value)) return true;
      const left = deadline - performance.now();
      if (left <= 50) {
        await timeout;
        return false;
      }
      await sleep(50);
    }
    return false;
  } finally {
    clearTimeout(timer);
  }
}

/**
 * Poll `sessions.retrieve` until the projection settles.
 *
 * `agent.session.idle` is broadcast before the in-process turn lease is
 * dropped, so a retrieve issued immediately after the terminal can still see
 * `status: in_progress` while the persisted `state` is already `idle`. Polling
 * records that window instead of hiding it or asserting a lucky timing.
 */
async function waitForSession(client, sessionId, predicate, timeoutMs = 5000) {
  const started = performance.now();
  const observed = [];
  let session;
  const settled = await waitForCondition(
    (signal) => client.beta.agents.sessions.retrieve(sessionId, {
      headers: CONTRACT_HEADERS, signal,
    }),
    (projection) => {
      session = projection;
      observed.push({
        atMs: performance.now() - started,
        state: session.state,
        status: session.status,
        lastItemSeq: session.lastItemSeq,
      });
      return predicate(session);
    },
    timeoutMs,
  );
  if (!session) throw new Error(`session ${sessionId} retrieve timed out after ${timeoutMs}ms`);
  return { session, settleMs: settled ? observed.at(-1).atMs : null, observed };
}

function assertTurnStartOrder(events, label) {
  const types = officialTypes(events);
  const sessionIndex = officialIndex(events, 'agent.session.in_progress');
  const createdIndex = officialIndex(events, 'agent.session.turn.created');
  const inProgressIndex = officialIndex(events, 'agent.session.turn.in_progress');
  check(
    `${label}: official turn start opens with session.in_progress`,
    sessionIndex >= 0 && createdIndex >= 0 && inProgressIndex >= 0,
    types,
  );
  check(
    `${label}: session.in_progress precedes turn.created`,
    sessionIndex < createdIndex,
    { sessionIndex, createdIndex, types },
  );
  check(
    `${label}: turn.created precedes turn.in_progress`,
    createdIndex < inProgressIndex,
    { createdIndex, inProgressIndex, types },
  );
}

function assertTurnIdentity(events, label) {
  const turnCreated = findOfficial(events, 'agent.session.turn.created');
  const turnId = turnCreated?.turn?.id;
  check(`${label}: turn.created carries a turn id`, typeof turnId === 'string' && turnId.length > 0, turnCreated);
  // `agent.session.created` is a session frame, not a turn frame. Every other
  // official frame must name the same turn; frames with no recoverable turn id
  // are a failure, not a silent skip.
  const named = officialEvents(events).filter((event) => event.type !== 'agent.session.created');
  const anonymous = named.filter((event) => officialEventTurnId(event) === null);
  check(
    `${label}: every official turn frame names a turn`,
    anonymous.length === 0,
    anonymous.map((event) => event.type),
  );
  const mismatched = named.filter((event) => officialEventTurnId(event) !== turnId);
  check(
    `${label}: every official turn frame shares one turn id`,
    mismatched.length === 0,
    mismatched.map((event) => ({ type: event.type, turnId: officialEventTurnId(event) })),
  );
  return turnId;
}

/// Terminal frames are the ones that end the stream. Assert their own payload
/// carries the expected turn id instead of relying on any earlier frame.
function assertTerminalTurnIds(events, turnId, label) {
  const terminalTypes = [
    'agent.session.turn.completed',
    'agent.session.turn.failed',
    'agent.session.idle',
    'agent.session.failed',
    'error',
  ];
  const observed = [];
  for (const type of terminalTypes) {
    for (const event of events.filter((candidate) => candidate?.type === type)) {
      const observedTurnId = officialEventTurnId(event);
      observed.push({ type, turnId: observedTurnId, eventId: event.event_id ?? null });
      check(
        `${label}: ${type} carries the expected turn id`,
        typeof observedTurnId === 'string' && observedTurnId === turnId,
        { expected: turnId, observed: observedTurnId, eventId: event.event_id ?? null },
      );
    }
  }
  check(`${label}: at least one terminal frame names the turn`, observed.length > 0, observed);
  return observed;
}

function assertAssistantFinal(events, label) {
  const done = assistantDoneEvents(events);
  check(`${label}: exactly one assistant turn.item.done`, done.length === 1, done.map((event) => event.item));
  const item = done[0]?.item;
  check(`${label}: assistant item.done phase is final_answer`, item?.phase === 'final_answer', item);
  check(`${label}: assistant item.done status is completed`, item?.status === 'completed', item?.status);
  check(`${label}: assistant item.done output_index is 0`, done[0]?.output_index === 0, done[0]?.output_index);
  const text = outputTextOf(item);
  check(`${label}: assistant item.done carries non-empty output_text`, text.length > 0, item);
  const outputDone = findOfficial(events, 'agent.session.turn.output_text.done');
  check(`${label}: output_text.done matches the item text`, outputDone?.text === text, {
    outputDone: outputDone?.text,
    item: text,
  });
  return { event: done[0], item, text };
}

function assertOfficialItems(body, label) {
  const rows = body?.items ?? [];
  const data = body?.data ?? [];
  const lastSeq = new Map();
  for (const row of rows) {
    lastSeq.set(row.itemId, Math.max(lastSeq.get(row.itemId) ?? 0, row.seq));
  }
  const ids = data.map((item) => item.id);
  const idsInRawPage = ids.filter((id) => lastSeq.has(id));
  check(`${label}: data contains distinct item ids from the raw page`,
    new Set(ids).size === data.length && ids.every((id) => lastSeq.has(id)),
    { ids, rawItems: lastSeq.size });
  const groupMaxima = [...lastSeq.values()];
  const tailSeq = body?.order === 'desc' ? Math.min(...groupMaxima) : Math.max(...groupMaxima);
  check(`${label}: nextCursor is the last group's maximum seq when more items exist`,
    body?.has_more ? Number.isFinite(tailSeq) && body.nextCursor === tailSeq : body?.nextCursor === null,
    { nextCursor: body?.nextCursor, tailSeq, hasMore: body?.has_more });
  for (const item of data) {
    const outputStatuses = ['in_progress', 'completed', 'incomplete'];
    const callStatuses = [...outputStatuses, 'failed'];
    let fieldsMatch = false;
    switch (item.type) {
      case 'message':
        fieldsMatch = ['user', 'assistant'].includes(item.role)
          && outputStatuses.includes(item.status)
          && (item.role === 'user' ? item.phase === null : [null, 'commentary', 'final_answer'].includes(item.phase))
          && Array.isArray(item.content) && item.content.length === 1
          && item.content[0].type === (item.role === 'user' ? 'input_text' : 'output_text')
          && typeof item.content[0].text === 'string';
        break;
      case 'reasoning':
        fieldsMatch = item.status === null && Array.isArray(item.summary) && item.summary.length === 1
          && item.summary[0].type === 'summary_text' && typeof item.summary[0].text === 'string';
        break;
      case 'function_call':
        fieldsMatch = typeof item.call_id === 'string' && typeof item.name === 'string'
          && 'arguments' in item && callStatuses.includes(item.status);
        break;
      case 'function_call_output':
        fieldsMatch = typeof item.call_id === 'string' && callStatuses.includes(item.status)
          && (item.error === null || typeof item.error === 'string')
          && (item.output === null || typeof item.output === 'string');
        break;
    }
    check(`${label}: official item fields`, typeof item.id === 'string' && typeof item.turn_id === 'string'
      && !('seq' in item) && fieldsMatch, { id: item.id, type: item.type });
  }
  if (idsInRawPage.length === ids.length) {
    const seqs = ids.map((id) => lastSeq.get(id));
    const ordered = body?.order === 'desc'
      ? seqs.every((seq, index) => index === 0 || seq < seqs[index - 1])
      : seqs.every((seq, index) => index === 0 || seq > seqs[index - 1]);
    check(`${label}: official items follow the requested order`, ordered, { order: body?.order, ids });
  }
  return { data, rawItemCount: lastSeq.size };
}

export {
  CONTRACT_HEADERS, assertAssistantFinal, assertNoRawGap, assertOfficialItems,
  assertTerminalTurnIds, assertTurnIdentity, assertTurnStartOrder, check, checks, collectStream,
  countFrames, differences, eventBelongsToTurn, findOfficial, frameLabel, isGapFrame, isHeartbeat,
  isItemFrame, isOfficialEvent, isSessionFrame, isTurnFrame, itemText, officialEventTurnId,
  officialIndex, officialTypes, rawFrameSample, recordDifference, sleep, summarizeItems,
  turnTerminalReached, waitForCondition, waitForSession,
};
