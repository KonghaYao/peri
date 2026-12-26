// Shared assertions operate on the event stream as it was actually observed.
import {
  CONTRACT_HEADERS, countFrames, findOfficial, isGapFrame, officialEvents,
  officialEventTurnId, officialIndex, officialTypes, sleep, stubStats,
} from './sdk_session_events.mjs';

export const checks = [];
export function check(name, condition, detail) {
  checks.push({ name, ok: Boolean(condition), ...(detail === undefined ? {} : { detail }) });
  if (!condition) throw new Error(`assertion failed: ${name}${detail ? ` (${JSON.stringify(detail)})` : ''}`);
}

// Recorded differences are observations about known gaps. They are evidence,
// not passing assertions: the script must not claim the gap is correct.
export const differences = [];
export function recordDifference(name, observed, note) {
  differences.push({ name, observed, note, disposition: '记录差异（不视为通过）' });
}

export function assertNoRawGap(events, label) {
  const gaps = events.filter(isGapFrame);
  check(`${label}: raw frames carried no gap event`, gaps.length === 0, {
    gapFrames: gaps,
    rawEventTypes: countFrames(events),
  });
  return gaps;
}

function outputTextOf(item) {
  return (item?.content ?? [])
    .filter((part) => part?.type === 'output_text')
    .map((part) => part.text ?? '')
    .join('');
}

function assistantDoneEvents(events) {
  return events.filter(
    (event) => event?.type === 'agent.session.turn.item.done' && event.item?.role === 'assistant',
  );
}

export function assertTurnStartOrder(events, label) {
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

export function assertTurnIdentity(events, label) {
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
export function assertTerminalTurnIds(events, turnId, label) {
  const terminalTypes = [
    'agent.session.turn.completed',
    'agent.session.turn.failed',
    'agent.session.turn.cancelled',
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

export function assertAssistantFinal(events, label) {
  const done = assistantDoneEvents(events);
  check(`${label}: exactly one assistant turn.item.done`, done.length === 1, done.map((event) => event.item));
  const item = done[0]?.item;
  const added = events.find(event => event?.type === 'agent.session.turn.item.added'
    && event.item?.id === item?.id);
  check(`${label}: assistant introduction has an empty, in-progress item`,
    added?.output_index === 0 && added?.item?.status === 'in_progress'
      && Array.isArray(added.item.content) && added.item.content.length === 0, added);
  const part = events.find(event => event?.type === 'agent.session.turn.content_part.added'
    && event.item_id === item?.id);
  check(`${label}: content starts empty before deltas`,
    part?.output_index === 0 && part?.part?.text === '', part);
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

export function assertOfficialItems(body, label) {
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

export async function checkRejectedBatch({
  client, createdSessionId, summary, initialStats, fetched,
}) {
  // 3. Official batch envelope: rejected without creating a turn ------------
  const rejectStarted = performance.now();
  let batchProbe;
  try {
    await client.beta.agents.sessions.events.create(
      createdSessionId,
      {
        events: [
          {
            type: 'agent.session.input.message',
            input: [{ role: 'user', content: [{ type: 'input_text', text: 'S9a1 rejected batch A' }] }],
          },
          {
            type: 'agent.session.input.message',
            input: [{ role: 'user', content: [{ type: 'input_text', text: 'S9a1 rejected batch B' }] }],
          },
        ],
      },
      { headers: CONTRACT_HEADERS },
    );
    batchProbe = { accepted: true };
  } catch (error) {
    batchProbe = {
      accepted: false,
      status: error?.status,
      name: error?.name,
      message: error?.message,
      body: error?.error ?? null,
    };
  }
  summary.timings.batchRejectMs = performance.now() - rejectStarted;
  summary.batchEnvelopeProbe = batchProbe;
  check(
    'official multi-event batch is rejected (recorded, no turn)',
    batchProbe.accepted === false && batchProbe.status === 400,
    batchProbe,
  );
  await sleep(150);
  const statsAfterReject = await stubStats();
  const afterReject = await client.beta.agents.sessions.retrieve(createdSessionId, {
    headers: CONTRACT_HEADERS,
  });
  check(
    'rejected batch started no model call',
    typeof statsAfterReject.mainCalls === 'number'
      && typeof initialStats.mainCalls === 'number'
      && statsAfterReject.mainCalls === initialStats.mainCalls,
    { before: initialStats.mainCalls, after: statsAfterReject.mainCalls },
  );
  check(
    'rejected batch left lastItemSeq unchanged',
    typeof afterReject.lastItemSeq === 'number'
      && typeof fetched.lastItemSeq === 'number'
      && afterReject.lastItemSeq === fetched.lastItemSeq,
    { before: fetched.lastItemSeq, after: afterReject.lastItemSeq },
  );
}
