// SDK stream reads, monotonic deadlines and decoders used by every scenario.
export const STUB_URL = process.env.PERI_MODEL_STUB_URL ?? 'http://127.0.0.1:9496';
export const TIMEOUT_MS = Number(process.env.PERI_E2E_TIMEOUT_MS ?? '180000');
export const CONTRACT_HEADERS = { 'x-peri-swarm-expect': '1', 'OpenAI-Beta': 'agents=v1' };

// A gap frame has no `type`: the gateway sends `{fromSeq, toSeq}`. A frame with
// either boundary field is a gap and must be checked on the raw stream, before
// any per-turn filtering can drop it.
export function isGapFrame(event) {
  return event?.type === 'gap'
    || typeof event?.fromSeq === 'number'
    || typeof event?.toSeq === 'number';
}

export function rawFrameSample(events, limit = 10) {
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

export function sleep(milliseconds) {
  return new Promise((resolve) => setTimeout(resolve, milliseconds));
}

export async function stubStats(signal) {
  const response = await fetch(`${STUB_URL}/__stats`, { signal });
  if (!response.ok) throw new Error(`model stub /__stats returned ${response.status}`);
  return response.json();
}

function itemLabel(item) {
  const payload = item.payload ?? {};
  if (payload.complete) return 'message:complete';
  if (payload.delta) return 'message:delta';
  return item.kind;
}

export function summarizeItems(items) {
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
export function isOfficialEvent(event) {
  return typeof event?.type === 'string'
    && (event.type.startsWith('agent.session.') || event.type === 'error');
}

export function isItemFrame(event) {
  return typeof event?.itemId === 'string' && typeof event?.seq === 'number';
}

export function isTurnFrame(event) {
  return typeof event?.state === 'string' && typeof event?.requestId === 'string';
}

export function isSessionFrame(event) {
  return event?.object === 'agent.session'
    && typeof event?.logicalId === 'string'
    && typeof event?.created === 'boolean';
}

export function isHeartbeat(event) {
  return typeof event?.lastItemSeq === 'number'
    && event?.itemId === undefined
    && event?.state === undefined
    && event?.type === undefined;
}

export function frameLabel(event) {
  if (isGapFrame(event)) return 'gap';
  if (isOfficialEvent(event)) return event.type;
  if (isItemFrame(event)) return 'gateway.item';
  if (isTurnFrame(event)) return `gateway.turn.${event.state}`;
  if (isSessionFrame(event)) return 'gateway.session';
  if (isHeartbeat(event)) return 'heartbeat';
  return 'unknown';
}

export function countFrames(events) {
  const counts = {};
  for (const event of events) {
    const label = frameLabel(event);
    counts[label] = (counts[label] ?? 0) + 1;
  }
  return counts;
}

export function officialEvents(events) {
  return events.filter(isOfficialEvent);
}

export function officialTypes(events) {
  return officialEvents(events).map((event) => event.type);
}

export function findOfficial(events, type) {
  return events.find((event) => event?.type === type);
}

export function officialIndex(events, type) {
  return events.findIndex((event) => event?.type === type);
}

/**
 * Turn identity carried by one official frame.
 *
 * `turn.created`/`item.*`/`turn.completed` carry `turn.id` or `turn_id`.
 * `session.in_progress`/`idle`/`failed` and `error` carry only an `event_id`
 * derived from the turn id, so recover it from there.
 */
export function officialEventTurnId(event) {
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
export function eventBelongsToTurn(event, turnId, firstItemSeq) {
  if (isItemFrame(event)) {
    return typeof firstItemSeq === 'number' && event.seq >= firstItemSeq;
  }
  if (isTurnFrame(event)) return event.turnId === turnId;
  if (isOfficialEvent(event)) return officialEventTurnId(event) === turnId;
  return false;
}

export function turnTerminalReached(event, turnId) {
  if (event?.type !== 'agent.session.idle' && event?.type !== 'agent.session.failed') {
    return false;
  }
  // Use the terminal frame's own derived turn identity. Scanning all collected
  // events would let a replayed terminal from the previous turn end the stream
  // before the submitted turn starts.
  return officialEventTurnId(event) === turnId;
}

export function itemText(item) {
  return (item?.content ?? []).map((part) => part?.text ?? '').join('');
}

/**
 * Consume one SSE stream until `terminal(event)`.
 *
 * The iteration promise settles only after the async iterator has been closed,
 * so a later `AgentSessionCreateStream.finalResult()` observes the collected
 * events. A timeout aborts the local request and returns `outcome=timeout`
 * without claiming a terminal was observed.
 */
export async function collectStream(stream, terminal, timeoutMs, onEvent) {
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
export async function waitForCondition(read, predicate, timeoutMs) {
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
export async function waitForSession(client, sessionId, predicate, timeoutMs = 5000) {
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
