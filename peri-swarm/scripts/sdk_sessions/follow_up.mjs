import crypto from 'node:crypto';
import { isDeepStrictEqual } from 'node:util';
import {
  TIMEOUT_MS, CONTRACT_HEADERS, isGapFrame, rawFrameSample, stubStats, summarizeItems,
  isOfficialEvent, isItemFrame, isTurnFrame, isSessionFrame, isHeartbeat, countFrames,
  officialTypes, findOfficial, officialIndex, officialEventTurnId, eventBelongsToTurn,
  turnTerminalReached, itemText, collectStream, waitForSession,
} from '../sdk_session_events.mjs';
import {
  check, recordDifference, assertNoRawGap, assertTurnStartOrder, assertTurnIdentity,
  assertTerminalTurnIds, assertAssistantFinal,
} from '../sdk_session_checks.mjs';

export async function checkContinuation({
  summary, client, continuingClient, createdSessionId, verificationCode,
  followUp, fetched, initialStats, initialTurn,
}) {
  const sessionEvents = continuingClient.beta.agents.sessions.events;
  const streamStarted = performance.now();
  const inputId = crypto.randomUUID();
  const expectedFollowUpTurnId = `turn_input_${inputId}`;
  const stream = await sessionEvents.stream(createdSessionId, { headers: CONTRACT_HEADERS });
  const streamOpenedAt = performance.now();
  summary.timings.sseOpenMs = streamOpenedAt - streamStarted;
  const followUpReader = collectStream(
    stream,
    (event) => turnTerminalReached(event, expectedFollowUpTurnId),
    TIMEOUT_MS,
  );
  const postStarted = performance.now();
  summary.timings.ssePostGapMs = postStarted - streamOpenedAt;
  const submitFollowUp = () => sessionEvents.create(
    createdSessionId,
    {
      'Idempotency-Key': inputId,
      events: [{
        type: 'agent.session.input.message',
        input: [{ type: 'message', role: 'user', content: [{ type: 'input_text', text: followUp }] }],
      }],
    },
    { headers: CONTRACT_HEADERS },
  ).asResponse();
  const acceptedResponse = await submitFollowUp();
  check('SDK events.create returned HTTP 202', acceptedResponse.status === 202, acceptedResponse.status);
  const accepted = await acceptedResponse.json();
  summary.timings.eventsPostMs = performance.now() - postStarted;
  summary.accepted = accepted;
  check('events POST accepted the input', accepted?.accepted === true, accepted);
  check('events POST echoes the input id', accepted?.inputId === inputId, accepted);
  check('events POST disposition inserted', accepted?.disposition === 'inserted', accepted);
  check('events POST reports turn mode', accepted?.mode === 'turn', accepted?.mode);
  check(
    'events POST receipt advances lastItemSeq by the user item',
    accepted?.lastItemSeq === fetched.lastItemSeq + 1,
    { receipt: accepted?.lastItemSeq, before: fetched.lastItemSeq },
  );

  const followUpRun = await followUpReader;
  const followUpRawGaps = assertNoRawGap(followUpRun.events, 'follow-up stream (raw)');
  const followUpEvents = followUpRun.events.filter(
    (event) => eventBelongsToTurn(event, expectedFollowUpTurnId, accepted.lastItemSeq),
  );
  const unexpectedTurnIds = [
    ...new Set(
      followUpRun.events
        .filter(isOfficialEvent)
        .map(officialEventTurnId)
        .filter((turnId) => turnId !== null && turnId !== expectedFollowUpTurnId),
    ),
  ];
  summary.timings.sseMs = performance.now() - streamStarted;
  summary.followUpStream = {
    rawEventCount: followUpRun.events.length,
    rawEventTypes: countFrames(followUpRun.events),
    unexpectedTurnIds,
    turnEventCount: followUpEvents.length,
    eventTypes: countFrames(followUpEvents),
    officialTypes: officialTypes(followUpEvents),
    outcome: followUpRun.outcome,
    error: followUpRun.error?.message ?? null,
  };
  check('SSE stream reached a terminal official frame', followUpRun.outcome === 'terminal', {
    outcome: followUpRun.outcome,
    error: followUpRun.error?.message ?? null,
  });
  check('follow-up stream emitted no error frame', officialIndex(followUpEvents, 'error') === -1);
  check('follow-up stream emitted no failure frame', officialIndex(followUpEvents, 'agent.session.failed') === -1);
  summary.followUpStream.rawGapCount = followUpRawGaps.length;
  summary.followUpStream.rawGapFrames = followUpRawGaps;
  summary.followUpStream.rawFrameSamples = rawFrameSample(followUpRun.events);
  check(
    'follow-up stream observed the submitted turn',
    followUpEvents.length > 0,
    { expectedTurnId: expectedFollowUpTurnId, rawEventTypes: summary.followUpStream.rawEventTypes },
  );
  check('SDK tail subscription skipped earlier turns', unexpectedTurnIds.length === 0, unexpectedTurnIds);

  assertTurnStartOrder(followUpEvents, 'follow-up stream');
  const followUpTurnId = assertTurnIdentity(followUpEvents, 'follow-up stream');
  assertTerminalTurnIds(followUpEvents, followUpTurnId, 'follow-up stream');
  check(
    'follow-up turn id derives from the submitted input id',
    followUpTurnId === expectedFollowUpTurnId,
    { observed: followUpTurnId, expected: expectedFollowUpTurnId },
  );
  const userAddedEvents = followUpEvents.filter(
    (event) => event?.type === 'agent.session.turn.item.added' && event.item?.role === 'user',
  );
  check('follow-up stream carries one user item', userAddedEvents.length === 1, officialTypes(followUpEvents));
  const [userAdded] = userAddedEvents;
  check('follow-up user item text is the submitted text', itemText(userAdded?.item) === followUp, {
    item: itemText(userAdded?.item),
    submitted: followUp,
  });
  check('follow-up user item shares the turn id', userAdded?.turn_id === followUpTurnId);
  const followUpFinal = assertAssistantFinal(followUpEvents, 'follow-up stream');
  check('follow-up recalled the verification code from the first turn', followUpFinal.text === verificationCode, {
    expected: verificationCode,
    actual: followUpFinal.text,
  });
  const followUpCompleted = findOfficial(followUpEvents, 'agent.session.turn.completed');
  check(
    'follow-up stream reports a completed turn',
    followUpCompleted?.turn?.status === 'completed',
    followUpCompleted?.turn,
  );
  const followUpIdle = findOfficial(followUpEvents, 'agent.session.idle');
  check('follow-up stream ends with agent.session.idle', Boolean(followUpIdle), officialTypes(followUpEvents));
  check('follow-up idle session id matches', followUpIdle?.session?.id === createdSessionId);
  check('follow-up idle status is idle', followUpIdle?.session?.status === 'idle', followUpIdle?.session?.status);

  const sseItems = followUpEvents.filter(isItemFrame);
  const sseTurns = followUpEvents.filter(isTurnFrame);
  const sseOther = followUpEvents.filter(
    (event) => !isItemFrame(event) && !isTurnFrame(event) && !isOfficialEvent(event),
  );
  summary.sse = {
    eventCount: followUpEvents.length,
    turnStates: sseTurns.map((event) => event.state),
    seqs: sseItems.map((item) => item.seq),
    items: summarizeItems(sseItems),
    other: sseOther.map((event) => {
      if (event?.fromSeq !== undefined) return { gap: event };
      if (isHeartbeat(event)) return { heartbeat: event };
      if (isSessionFrame(event)) return { session: { id: event.logicalId, created: event.created } };
      return { unknown: event };
    }),
  };

  check(
    'SSE reported the gateway turn started and completed',
    sseTurns.length === 2
      && sseTurns[0]?.state === 'started'
      && sseTurns[1]?.state === 'completed',
    sseTurns,
  );
  check(
    'SSE turn events share one request id',
    typeof sseTurns[0]?.requestId === 'string'
      && typeof sseTurns[1]?.requestId === 'string'
      && sseTurns[0].requestId === sseTurns[1].requestId,
    sseTurns,
  );
  check(
    'SSE item seq starts at the accepted user item',
    typeof sseItems[0]?.seq === 'number'
      && typeof accepted.lastItemSeq === 'number'
      && sseItems[0].seq === accepted.lastItemSeq,
    { first: sseItems[0]?.seq, receipt: accepted.lastItemSeq },
  );
  for (let index = 1; index < sseItems.length; index += 1) {
    if (sseItems[index].seq !== sseItems[index - 1].seq + 1) {
      check('SSE item seq is contiguous', false, {
        previous: sseItems[index - 1].seq,
        current: sseItems[index].seq,
      });
    }
  }
  // 实时 delta 没有持久游标；只有 item 行参与 seq 和回放比较。
  const sseDeltas = followUpEvents.filter((event) => event?.type === 'agent.session.turn.output_text.delta');
  const sseComplete = sseItems.find((item) => item.kind === 'message' && item.payload?.complete === true);
  const sseDeltaText = sseDeltas.map((event) => event.delta).join('');
  summary.sse.textDeltaCount = sseDeltas.length;
  check('follow-up uses default random alphanumeric delta padding',
    sseDeltas.every(event => typeof event.obfuscation === 'string' && /^[a-z0-9]+$/i.test(event.obfuscation)));
  check('SSE streamed at least two text deltas', sseDeltas.length >= 2, sseDeltas.length);
  check('SSE ended with a complete message', Boolean(sseComplete), summarizeItems(sseItems));
  check('SSE deltas concatenate to the complete text', sseDeltaText === sseComplete?.payload?.text, {
    delta: sseDeltaText,
    complete: sseComplete?.payload?.text,
  });
  check(
    'SSE deltas and the complete item share one item id',
    sseDeltas.every((event) => event.item_id === sseComplete?.itemId && event.turn_id === followUpTurnId),
    { complete: sseComplete?.itemId, deltas: sseDeltas.map((event) => event.item_id) },
  );
  check(
    'assistant item.done id matches the gateway complete item',
    typeof followUpFinal.item?.id === 'string'
      && typeof sseComplete?.itemId === 'string'
      && followUpFinal.item.id === sseComplete.itemId,
    { official: followUpFinal.item?.id, gateway: sseComplete?.itemId },
  );
  check(
    'assistant item.done seq matches the gateway complete row',
    followUpFinal.event?.event_id === `evt_item_${sseComplete?.seq}_done`,
    { event_id: followUpFinal.event?.event_id, seq: sseComplete?.seq },
  );
  check(
    'assistant item.done text matches the gateway complete text',
    followUpFinal.text === sseComplete?.payload?.text,
    { official: followUpFinal.text, gateway: sseComplete?.payload?.text },
  );

  const finalStats = await stubStats();
  const newModelCalls = finalStats.turns.filter((turn) => turn.n > initialTurn.n);
  check(
    'model stub received exactly one follow-up call',
    finalStats.mainCalls === initialStats.mainCalls + 1
      && newModelCalls.length === 1
      && newModelCalls[0].kind === 'final'
      && newModelCalls[0].lastUserText === followUp,
    newModelCalls,
  );
  const [followUpTurn] = newModelCalls;
  check('SSE complete text equals the stub reply', sseComplete?.payload?.text === followUpTurn.reply, {
    item: sseComplete?.payload?.text,
    stub: followUpTurn.reply,
  });
  summary.modelStub = {
    mainCalls: finalStats.mainCalls,
    helperCalls: finalStats.helperCalls,
    otherCalls: finalStats.otherCalls,
    turns: finalStats.turns,
  };
  recordDifference(
    'turn 用量',
    {
      item_done_usage: followUpFinal.event?.usage ?? null,
      turn_completed_usage: followUpCompleted?.usage ?? null,
      turn_usage: followUpCompleted?.turn?.usage ?? null,
    },
    'turn 用量记录网关实际观察到的调用和 token，缺失项随上游回执而异。',
  );
  recordDifference(
    'item.added.output_index',
    { output_index: userAdded?.output_index ?? null },
    '用户输入没有输出序号，助手开始和完成帧都应携带输出序号。',
  );
  recordDifference(
    '官方文本 delta 帧',
    { officialTypes: officialTypes(followUpEvents) },
    '回放为单条全文 delta，实时为逐 chunk delta；实时与回放 delta 的 event_id 不保证一致。',
  );

  const afterFollowUpWait = await waitForSession(
    client,
    createdSessionId,
    (session) => session.state === 'idle' && session.status === 'idle',
  );
  const afterFollowUp = afterFollowUpWait.session;
  summary.afterFollowUp = {
    state: afterFollowUp.state,
    status: afterFollowUp.status,
    statusSettleMs: afterFollowUpWait.settleMs,
    lastItemSeq: afterFollowUp.lastItemSeq,
    rootSessionId: afterFollowUp.rootSessionId,
    created_at: afterFollowUp.created_at,
    last_active_at: afterFollowUp.last_active_at,
  };
  check('follow-up status settles to idle', afterFollowUpWait.settleMs !== null, afterFollowUpWait.observed);
  check('follow-up turn left the session idle', afterFollowUp.state === 'idle', afterFollowUp.state);
  check('follow-up status is idle', afterFollowUp.status === 'idle', afterFollowUp.status);
  check(
    'follow-up advanced lastItemSeq to the SSE tail',
    typeof afterFollowUp.lastItemSeq === 'number'
      && typeof sseItems[sseItems.length - 1]?.seq === 'number'
      && afterFollowUp.lastItemSeq === sseItems[sseItems.length - 1].seq,
    { session: afterFollowUp.lastItemSeq, sse: sseItems[sseItems.length - 1]?.seq },
  );
  check('same session across every call', afterFollowUp.id === createdSessionId);
  check('follow-up kept the root session id', afterFollowUp.rootSessionId === fetched.rootSessionId, {
    before: fetched.rootSessionId,
    after: afterFollowUp.rootSessionId,
  });
  check(
    'follow-up advanced last_active_at',
    afterFollowUp.last_active_at >= fetched.last_active_at,
    { before: fetched.last_active_at, after: afterFollowUp.last_active_at },
  );

  // Resume from the live user item's seq, as a client that missed the answer would.
  const checkpoint = sseItems[0].seq;
  const replayStream = await sessionEvents.stream(createdSessionId, { include_obfuscation: false }, {
    headers: { ...CONTRACT_HEADERS, 'Last-Event-ID': String(checkpoint) },
  });
  const replayRun = await collectStream(
    replayStream,
    (event) => turnTerminalReached(event, followUpTurnId) || isGapFrame(event),
    TIMEOUT_MS,
  );
  check('reconnect can disable connection-local padding',
    replayRun.events.every(event => !('obfuscation' in event)));
  const replayRawGaps = assertNoRawGap(replayRun.events, 'reconnect stream (raw)');
  const replayItems = replayRun.events.filter(isItemFrame);
  const replayDeltas = replayRun.events.filter((event) => event?.type === 'agent.session.turn.output_text.delta');
  const remainingItems = sseItems.slice(1);
  summary.reconnect = {
    lastEventId: checkpoint,
    outcome: replayRun.outcome,
    rawEventTypes: countFrames(replayRun.events),
    itemSeqs: replayItems.map((item) => item.seq),
  };
  check('SDK reconnect reached the follow-up terminal', replayRun.outcome === 'terminal', {
    ...summary.reconnect,
    error: replayRun.error?.message,
  });
  check(
    'SDK reconnect replayed exactly the rows after the checkpoint',
    isDeepStrictEqual(replayItems, remainingItems),
    { replayed: summarizeItems(replayItems), expected: summarizeItems(remainingItems) },
  );
  assertTerminalTurnIds(replayRun.events, followUpTurnId, 'reconnect stream');
  check(
    'SDK reconnect replayed exactly one full-text delta',
    replayDeltas.length === 1
      && replayDeltas[0].turn_id === followUpTurnId
      && replayDeltas[0].item_id === sseComplete?.itemId
      && replayDeltas[0].delta === sseComplete?.payload?.text,
    replayDeltas,
  );
  const replayFinal = assertAssistantFinal(replayRun.events, 'reconnect stream');
  check(
    'SDK reconnect replayed the same assistant item and answer',
    replayFinal.event.turn_id === followUpTurnId
      && replayFinal.event.event_id === followUpFinal.event.event_id
      && replayFinal.item.id === followUpFinal.item.id
      && replayFinal.text === verificationCode,
    replayFinal,
  );
  check(
    'SDK reconnect reached idle for the same session',
    findOfficial(replayRun.events, 'agent.session.idle')?.session?.id === createdSessionId,
    officialTypes(replayRun.events),
  );

  const retriedResponse = await submitFollowUp();
  check('repeated SDK events.create returned HTTP 202', retriedResponse.status === 202, retriedResponse.status);
  const retried = await retriedResponse.json();
  summary.retried = retried;
  check(
    'repeated SDK events.create preserved the receipt and the item cursor',
    retried?.accepted === true
      && retried.inputId === inputId
      && retried.disposition === 'existing'
      && retried.lastItemSeq === afterFollowUp.lastItemSeq,
    retried,
  );
  const afterRetry = await continuingClient.beta.agents.sessions.retrieve(createdSessionId, {
    headers: CONTRACT_HEADERS,
  });
  check(
    'repeated SDK events.create left the session idle and history unchanged',
    afterRetry.status === 'idle' && afterRetry.lastItemSeq === afterFollowUp.lastItemSeq,
    { status: afterRetry.status, lastItemSeq: afterRetry.lastItemSeq },
  );
  const statsAfterRetry = await stubStats();
  check(
    'SDK reconnect and repeated events.create started no additional model call',
    statsAfterRetry.mainCalls === finalStats.mainCalls,
    { before: finalStats.mainCalls, after: statsAfterRetry.mainCalls },
  );

  return {
    sessionEvents, followUpTurnId, sseComplete, followUpTurn, afterFollowUp,
    followUpRun, followUpRawGaps, replayRun, replayRawGaps,
  };
}
