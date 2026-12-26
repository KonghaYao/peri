import crypto from 'node:crypto';
import {
  TIMEOUT_MS, CONTRACT_HEADERS, rawFrameSample, sleep, stubStats, isTurnFrame,
  frameLabel, countFrames, officialTypes, findOfficial, officialIndex, officialEventTurnId,
  eventBelongsToTurn, turnTerminalReached, collectStream, waitForCondition, waitForSession,
} from '../sdk_session_events.mjs';
import {
  check, recordDifference, assertNoRawGap, assertTerminalTurnIds,
} from '../sdk_session_checks.mjs';

export async function checkCancellation({
  summary, client, sessionEvents, createdSessionId, createTurnId, followUpTurnId, afterFollowUp,
}) {
  // 6. deterministic cancellation path -------------------------------------
  // The stub streams slowly (`PERI_STUB_CHUNK_DELAY_MS`) so the driver can
  // cancel after the turn starts. A host cancellation must reach the SDK
  // as a distinct terminal even if the gateway's custom stop is completed.
  //
  // A provider 400 is not a deterministic failure here: an unknown
  // `[[tool:...]]` directive made the stub answer 400, and the ACP prompt still
  // returned a normal stop reason with no assistant output (observed while
  // developing this driver). The cancellation path is the contract-defined
  // terminal this script can drive without killing a process mid-run.
  const cancelStreamStarted = performance.now();
  const cancelInputId = crypto.randomUUID();
  const cancelControlId = crypto.randomUUID();
  const expectedCancelTurnId = `turn_input_${cancelInputId}`;
  const cancelText = `S9a1 cancellation probe ${cancelInputId}: stream slowly, then cancel.`;
  const cancelStream = await client.beta.agents.sessions.events.stream(
    createdSessionId,
    { after: afterFollowUp.lastItemSeq },
    { headers: CONTRACT_HEADERS },
  );
  let resolveCancelStarted;
  const cancelStarted = new Promise((resolve) => {
    resolveCancelStarted = resolve;
  });
  const cancelTiming = { firstFrames: [] };
  const cancelReader = collectStream(
    cancelStream,
    (event) => turnTerminalReached(event, expectedCancelTurnId),
    TIMEOUT_MS,
    (event) => {
      if (cancelTiming.firstFrames.length < 8) {
        cancelTiming.firstFrames.push({
          atMs: performance.now() - cancelStreamStarted,
          label: frameLabel(event),
          turnId: officialEventTurnId(event),
        });
      }
      if (event?.type === 'agent.session.turn.created' && event.turn?.id === expectedCancelTurnId) {
        cancelTiming.turnStartedAtMs = performance.now() - cancelStreamStarted;
        resolveCancelStarted(true);
      }
    },
  );
  await sleep(100);
  const cancelAccepted = await client.post(`/agents/sessions/${createdSessionId}/events`, {
    body: {
      inputId: cancelInputId,
      kind: 'user',
      mode: 'turn',
      text: cancelText,
    },
    headers: CONTRACT_HEADERS,
  });
  check('cancel probe input was accepted', cancelAccepted?.accepted === true, cancelAccepted);
  const cancelTurnStarted = await waitForCondition(() => cancelStarted, Boolean, 5000);
  check('cancel probe turn started before the cancel', cancelTurnStarted === true, {
    expectedTurnId: expectedCancelTurnId,
    input: cancelAccepted,
  });
  // turn.created 先于宿主开始 provider 请求；确认 stub 已收到该轮，才测试在途取消。
  const providerStarted = await waitForCondition(
    (signal) => stubStats(signal),
    (stats) => stats.turns.some((turn) => turn.lastUserText === cancelText),
    5000,
  );
  check('cancel probe reached the model before cancellation', providerStarted);
  cancelTiming.controlSentAtMs = performance.now() - cancelStreamStarted;
  const cancelResponse = await sessionEvents.create(createdSessionId, {
    'Idempotency-Key': cancelControlId,
    events: [{ type: 'agent.session.input.cancel' }],
  }, { headers: CONTRACT_HEADERS }).asResponse();
  check('SDK cancel returned HTTP 202', cancelResponse.status === 202, cancelResponse.status);
  const cancelControl = await cancelResponse.json();
  cancelTiming.controlReturnedAtMs = performance.now() - cancelStreamStarted;
  summary.timings.cancelPostMs = performance.now() - cancelStreamStarted;
  summary.cancelAccepted = { input: cancelAccepted, control: cancelControl };
  check('control cancel was accepted', cancelControl?.accepted === true, cancelControl);
  check('control cancel echoes the control input id', cancelControl?.inputId === cancelControlId, cancelControl);
  const cancelled = await cancelReader;
  const cancelEvents = cancelled.events.filter(
    (event) => eventBelongsToTurn(event, expectedCancelTurnId, cancelAccepted.lastItemSeq),
  );
  cancelTiming.terminalAtMs = performance.now() - cancelStreamStarted;
  summary.timings.cancelStreamMs = performance.now() - cancelStreamStarted;
  summary.cancelTiming = cancelTiming;
  summary.cancelStream = {
    rawEventCount: cancelled.events.length,
    rawEventTypes: countFrames(cancelled.events),
    turnEventCount: cancelEvents.length,
    eventTypes: countFrames(cancelEvents),
    officialTypes: officialTypes(cancelEvents),
    outcome: cancelled.outcome,
    error: cancelled.error?.message ?? null,
  };
  check('cancel stream reached a terminal official frame', cancelled.outcome === 'terminal', {
    outcome: cancelled.outcome,
    error: cancelled.error?.message ?? null,
  });
  check('cancel stream did not throw in the SDK reader', cancelled.error === null, cancelled.error?.message);
  const cancelRawGaps = assertNoRawGap(cancelled.events, 'cancel stream (raw)');
  summary.cancelStream.rawGapCount = cancelRawGaps.length;
  summary.cancelStream.rawGapFrames = cancelRawGaps;
  summary.cancelStream.rawFrameSamples = rawFrameSample(cancelled.events);
  check(
    'cancel stream observed the submitted turn',
    cancelEvents.length > 0,
    { expectedTurnId: expectedCancelTurnId, rawEventTypes: summary.cancelStream.rawEventTypes },
  );
  const terminals = cancelEvents.filter((event) => [
    'agent.session.turn.cancelled',
    'agent.session.turn.completed',
    'agent.session.turn.failed',
  ].includes(event?.type));
  check('cancel stream carries exactly one turn terminal', terminals.length === 1, officialTypes(cancelEvents));
  const [cancelTerminal] = terminals;
  const cancelIdle = findOfficial(cancelEvents, 'agent.session.idle');
  const cancelGatewayTurn = cancelEvents.find(
    (event) => isTurnFrame(event) && event.state === 'completed',
  );
  assertTerminalTurnIds(cancelEvents, expectedCancelTurnId, 'cancel stream');
  check(
    'cancel stream event type matches the turn outcome',
    ['cancelled', 'completed'].includes(cancelTerminal.turn?.status)
      && cancelTerminal.type === `agent.session.turn.${cancelTerminal.turn.status}`
      && (cancelGatewayTurn?.stopReason !== 'cancelled' || cancelTerminal.turn.status === 'cancelled'),
    { type: cancelTerminal.type, status: cancelTerminal.turn?.status, stopReason: cancelGatewayTurn?.stopReason },
  );
  check('cancel stream ends with agent.session.idle', Boolean(cancelIdle), officialTypes(cancelEvents));
  check('cancelled session is idle', cancelIdle?.session?.status === 'idle', cancelIdle?.session?.status);
  check('cancel stream emitted no error frame', officialIndex(cancelEvents, 'error') === -1);
  check('cancel stream emitted no failure frame', officialIndex(cancelEvents, 'agent.session.failed') === -1);
  summary.cancelFrames = {
    turn_id: cancelTerminal.turn_id,
    official_status: cancelTerminal.turn.status,
    gateway_stop_reason: cancelGatewayTurn?.stopReason ?? null,
    session_status: cancelIdle?.session?.status,
  };
  if (cancelTerminal.turn.status !== 'cancelled') {
    recordDifference(
      '真实 provider 流上的官方取消未以 cancelled 终止',
      { ...cancelTiming, officialStatus: cancelTerminal.turn.status, gatewayStopReason: cancelGatewayTurn?.stopReason ?? null },
      '网关受理了取消，但宿主未报告 cancelled。脚本将宿主终态原样记录，不把它算作取消成功。',
    );
  }

  const afterCancelWait = await waitForSession(
    client,
    createdSessionId,
    (session) => session.state === 'idle' && session.status === 'idle',
  );
  const afterCancel = afterCancelWait.session;
  summary.afterCancel = {
    state: afterCancel.state,
    status: afterCancel.status,
    statusSettleMs: afterCancelWait.settleMs,
    lastItemSeq: afterCancel.lastItemSeq,
    error: afterCancel.error ?? null,
  };
  check('cancelled session status settles to idle', afterCancelWait.settleMs !== null, afterCancelWait.observed);
  check('cancelled turn left the session idle', afterCancel.state === 'idle', afterCancel.state);
  check('cancelled turn status is idle', afterCancel.status === 'idle', afterCancel.status);

  // 7. official turns list --------------------------------------------------
  const turnsStarted = performance.now();
  const turnsPage = await client.beta.agents.sessions.turns.list(
    createdSessionId,
    { order: 'asc', limit: 10 },
    { headers: CONTRACT_HEADERS },
  );
  summary.timings.turnsMs = performance.now() - turnsStarted;
  const turns = turnsPage.data ?? [];
  summary.turns = {
    count: turns.length,
    hasMore: turnsPage.has_more,
    bodyHasMore: turnsPage.body?.has_more,
    bodyHasMoreCamel: turnsPage.body?.hasMore,
    turns: turns.map((turn) => ({
      id: turn.id,
      status: turn.status,
      agent_id: turn.agent_id,
      subagent_id: turn.subagent_id,
      created_at: turn.created_at,
      completed_at: turn.completed_at,
      error: turn.error ?? null,
      usage: turn.usage ?? null,
    })),
  };
  check(
    'turns list exposes boolean has_more and hasMore',
    typeof turnsPage.body?.has_more === 'boolean' && typeof turnsPage.body?.hasMore === 'boolean',
    { has_more: turnsPage.body?.has_more, hasMore: turnsPage.body?.hasMore },
  );
  check(
    'turns list answers has_more and hasMore consistently',
    turnsPage.body.has_more === turnsPage.body.hasMore,
    { has_more: turnsPage.body.has_more, hasMore: turnsPage.body.hasMore },
  );
  check(
    'turns SDK has_more matches the body',
    typeof turnsPage.has_more === 'boolean' && turnsPage.has_more === turnsPage.body.has_more,
    { sdk: turnsPage.has_more, body: turnsPage.body.has_more },
  );
  check('turns list has three turns', turns.length === 3, turns.map((turn) => turn.id));
  const turnById = new Map(turns.map((turn) => [turn.id, turn]));
  check(
    'turn ids match the create, follow-up and cancel streams',
    turnById.has(createTurnId)
      && turnById.has(followUpTurnId)
      && turnById.has(expectedCancelTurnId),
    { createTurnId, followUpTurnId, cancelTurnId: expectedCancelTurnId, list: turns.map((turn) => turn.id) },
  );
  check(
    'create turn persisted as completed',
    turnById.get(createTurnId)?.status === 'completed',
    turnById.get(createTurnId)?.status,
  );
  check(
    'follow-up turn persisted as completed',
    turnById.get(followUpTurnId)?.status === 'completed',
    turnById.get(followUpTurnId)?.status,
  );
  const persistedCancelStatus = turnById.get(expectedCancelTurnId)?.status;
  check(
    'cancel turn persisted the stream terminal status',
    typeof persistedCancelStatus === 'string'
      && persistedCancelStatus === cancelTerminal.turn.status,
    {
      persisted: persistedCancelStatus,
      stream: cancelTerminal.turn.status,
    },
  );
  recordDifference(
    'turn 的子 agent 与 usage',
    { agent_id: turns.map((turn) => turn.agent_id), subagent_id: turns.map((turn) => turn.subagent_id) },
    '本用例只运行根 Agent，没有派生子 Agent。',
  );
  return {
    cancelled, cancelRawGaps,
  };
}
