import { isDeepStrictEqual } from 'node:util';
import {
  CONTRACT_HEADERS, assertNoRawGap, assertOfficialItems, assertTerminalTurnIds, check,
  collectStream, countFrames, eventBelongsToTurn, findOfficial, frameLabel, isTurnFrame,
  officialEventTurnId, officialIndex, officialTypes, rawFrameSample, recordDifference, sleep,
  summarizeItems, turnTerminalReached, waitForCondition, waitForSession,
} from './sdk_session_events.mjs';

export async function checkRejectedBatch({
  client, createdSessionId, summary, stubStats, initialStats, fetched,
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

export async function checkItemPaging({
  client, createdSessionId, afterFollowUp, summary, followUpTurn, initialInput, createFinal,
  followUp, followUpTurnId, verificationCode, sseComplete,
}) {
  // 5. items GET (asc and desc, cursor paging) ------------------------------
  const itemsStarted = performance.now();
  const paginate = async (order, limit) => {
    const pages = [];
    let after;
    for (;;) {
      const query = { order, limit };
      if (after !== undefined) query.after = after;
      const page = await client.beta.agents.sessions.items.list(createdSessionId, query, {
        headers: CONTRACT_HEADERS,
      });
      const body = page.body ?? {};
      const dataShape = assertOfficialItems(body, `items ${order} page ${pages.length + 1}`);
      const sdkData = page.data ?? [];
      pages.push({
        query,
        count: (body.items ?? []).length,
        dataCount: dataShape.data.length,
        nextCursor: body.nextCursor,
        hasMore: body.has_more,
        hasMoreCamel: body.hasMore,
        sdkHasMore: page.has_more,
        sdkDataLength: sdkData.length,
        lastItemSeq: body.lastItemSeq,
        order: body.order,
        sdkDataIds: sdkData.map((item) => item.id),
      });
      check(`items ${order} page object is list`, body.object === 'list', body.object);
      check(`items ${order} page logical id`, body.logicalId === createdSessionId, body.logicalId);
      check(`items ${order} page order`, body.order === order, body.order);
      check(
        `items ${order} page respects the official item limit`,
        dataShape.data.length <= Math.min(limit, dataShape.rawItemCount),
        { data: dataShape.data.length, items: dataShape.rawItemCount, limit },
      );
      check(
        `items ${order} page lastItemSeq is a number`,
        typeof body.lastItemSeq === 'number' && body.lastItemSeq === afterFollowUp.lastItemSeq,
        { page: body.lastItemSeq, session: afterFollowUp.lastItemSeq },
      );
      check(
        `items ${order} body exposes boolean has_more and hasMore`,
        typeof body.has_more === 'boolean' && typeof body.hasMore === 'boolean',
        { has_more: body.has_more, hasMore: body.hasMore },
      );
      check(
        `items ${order} body answers has_more and hasMore consistently`,
        body.has_more === body.hasMore,
        { has_more: body.has_more, hasMore: body.hasMore },
      );
      check(
        `items ${order} SDK CursorPage has_more is boolean and matches the body`,
        typeof page.has_more === 'boolean' && page.has_more === body.has_more,
        { sdk: page.has_more, body: body.has_more },
      );
      check(
        `items ${order} SDK CursorPage data matches the body data`,
        sdkData.length === dataShape.data.length,
        { sdk: sdkData.length, body: dataShape.data.length },
      );
      for (const item of body.items ?? []) {
        if (item.seq === after) {
          check(`items ${order} cursor is exclusive`, false, { after });
        }
      }
      if (!body.hasMore) break;
      check(`items ${order} hasMore implies nextCursor`, typeof body.nextCursor === 'number', body.nextCursor);
      after = body.nextCursor;
      if (pages.length > 1000) throw new Error('items pagination did not terminate');
    }
    return pages;
  };

  const ascPages = await paginate('asc', 1);
  const descPages = await paginate('desc', 1);
  summary.timings.itemsMs = performance.now() - itemsStarted;
  summary.items = { ascPages, descPages };

  const ascItems = [];
  const descItems = [];
  // Fetch the full ascending set once for the content assertions and compare
  // it with the item-grouped windows above.
  const fullAsc = await client.beta.agents.sessions.items.list(
    createdSessionId,
    { order: 'asc', limit: 500 },
    { headers: CONTRACT_HEADERS },
  );
  const fullItems = fullAsc.body?.items ?? [];
  const fullData = assertOfficialItems(fullAsc.body, 'full asc items').data;
  summary.items.full = {
    count: fullItems.length,
    dataCount: fullData.length,
    lastItemSeq: fullAsc.body?.lastItemSeq,
    hasMore: fullAsc.body?.has_more,
    hasMoreCamel: fullAsc.body?.hasMore,
    sdkHasMore: fullAsc.has_more,
    sdkDataLength: (fullAsc.data ?? []).length,
    nextCursor: fullAsc.body?.nextCursor,
    data: fullData.map(({ id, type, turn_id }) => ({ id, type, turn_id })),
    items: summarizeItems(fullItems),
  };
  check('full asc read has no next page', fullAsc.body?.has_more === false, fullAsc.body?.has_more);
  check(
    'full asc read exposes boolean has_more and hasMore',
    typeof fullAsc.body?.has_more === 'boolean' && typeof fullAsc.body?.hasMore === 'boolean',
    { has_more: fullAsc.body?.has_more, hasMore: fullAsc.body?.hasMore },
  );
  check(
    'full asc read answers has_more and hasMore consistently',
    fullAsc.body.has_more === fullAsc.body.hasMore,
    { has_more: fullAsc.body.has_more, hasMore: fullAsc.body.hasMore },
  );
  check(
    'full asc SDK has_more is boolean and matches the body',
    typeof fullAsc.has_more === 'boolean' && fullAsc.has_more === fullAsc.body.has_more,
    { sdk: fullAsc.has_more, body: fullAsc.body.has_more },
  );
  check('full asc SDK data matches the body data', (fullAsc.data ?? []).length === fullData.length);
  check('full asc read covers every seq', fullItems.length === afterFollowUp.lastItemSeq, {
    count: fullItems.length,
    lastItemSeq: afterFollowUp.lastItemSeq,
  });
  check('full asc data is non-empty', fullData.length > 0, fullData.length);
  // 本场景只写根会话的用户消息和完成的助手消息，不含纯内部页。
  const expectedItemIds = new Set(fullItems.filter((row) => row.kind === 'message'
    && row.source?.agentId === 'root' && !row.truncated
    && (row.payload?.role === 'user' || row.payload?.complete === true)).map((row) => row.itemId));
  check('full asc data covers the mappable messages in this scenario',
    fullData.length === expectedItemIds.size && fullData.every((item) => expectedItemIds.has(item.id)),
    { data: fullData.map((item) => item.id), expected: [...expectedItemIds] });
  for (let index = 0; index < fullItems.length; index += 1) {
    if (fullItems[index].seq !== index + 1) {
      check('item seq is 1..N without gaps', false, { index, seq: fullItems[index].seq });
    }
  }
  const ascPageCursors = ascPages.map((page) => page.nextCursor);
  check('asc pagination produced multiple pages', ascPages.length >= 2, ascPages.length);
  check(
    'asc pagination reports hasMore until the end',
    ascPages.slice(0, -1).every((page) => page.hasMore === true) && ascPages.at(-1).hasMore === false,
    ascPages.map((page) => page.hasMore),
  );
  check('desc pagination produced multiple pages', descPages.length >= 2, descPages.length);
  check(
    'desc pagination reports hasMore until the end',
    descPages.slice(0, -1).every((page) => page.hasMore === true) && descPages.at(-1).hasMore === false,
    descPages.map((page) => page.hasMore),
  );

  // Rebuild the paged seq lists from fresh reads so the dedupe check is real.
  const readWindow = async (order, limit, after) => {
    const query = { order, limit };
    if (after !== undefined) query.after = after;
    const page = await client.beta.agents.sessions.items.list(createdSessionId, query, {
      headers: CONTRACT_HEADERS,
    });
    return page.body;
  };
  for (const order of ['asc', 'desc']) {
    const pages = order === 'asc' ? ascPages : descPages;
    const collected = [];
    for (const page of pages) {
      const body = await readWindow(order, page.query.limit, page.query.after);
      for (const item of body.items ?? []) collected.push(item.seq);
      check(`${order} page re-read matches its recorded count`, (body.items ?? []).length === page.count);
    }
    const unique = new Set(collected);
    check(`${order} paging has no duplicates`, unique.size === collected.length, collected);
    const expected = fullItems.map((item) => item.seq);
    const sorted = order === 'asc' ? [...expected] : [...expected].reverse();
    check(`${order} paging covers every item exactly once`, collected.join(',') === sorted.join(','), {
      got: collected,
      want: sorted,
    });
    if (order === 'asc') ascItems.push(...collected);
    else descItems.push(...collected);
  }
  check('asc and desc windows are reverses', ascItems.join(',') === [...descItems].reverse().join(','));

  const loggedFollowUp = fullItems.find(
    (item) => item.payload?.complete === true && item.payload?.text === followUpTurn.reply,
  );
  check('follow-up answer landed in items', Boolean(loggedFollowUp), summarizeItems(fullItems));
  const loggedConversation = fullData.filter((item) => item.type === 'message').map((item) => ({
    role: item.role,
    text: item.content[0]?.text,
    turn: item.turn_id,
  }));
  check(
    'official history contains both user and assistant turns exactly once, in order',
    isDeepStrictEqual(loggedConversation, [
      { role: 'user', text: initialInput, turn: createFinal.event?.turn_id },
      { role: 'assistant', text: createFinal.text, turn: createFinal.event?.turn_id },
      { role: 'user', text: followUp, turn: followUpTurnId },
      { role: 'assistant', text: verificationCode, turn: followUpTurnId },
    ]),
    loggedConversation,
  );
  check(
    'items complete item matches the SSE item',
    typeof loggedFollowUp?.itemId === 'string'
      && typeof sseComplete?.itemId === 'string'
      && loggedFollowUp.itemId === sseComplete.itemId,
    { items: loggedFollowUp?.itemId, sse: sseComplete?.itemId },
  );
  check(
    'items complete item seq matches the SSE seq',
    typeof loggedFollowUp?.seq === 'number'
      && typeof sseComplete?.seq === 'number'
      && loggedFollowUp.seq === sseComplete.seq,
    { items: loggedFollowUp?.seq, sse: sseComplete?.seq },
  );
  check(
    'items complete item persisted final_answer',
    loggedFollowUp?.payload?.phase === 'final_answer',
    loggedFollowUp?.payload?.phase,
  );

  // The official CursorPage now reads body.data/body.has_more; the gateway also
  // answers the Swarm `items`/`hasMore` view. Both are recorded and checked.
  const firstPage = ascPages[0];
  summary.sdkPageShape = {
    note: 'openai@7.60.0 CursorPage reads body.data/body.has_more; peri-swarm emits data plus items/hasMore/has_more',
    sdkDataLength: firstPage.sdkDataLength,
    bodyDataCount: firstPage.dataCount,
    sdkHasMore: firstPage.sdkHasMore,
    bodyHasMore: firstPage.hasMore,
    bodyHasMoreCamel: firstPage.hasMoreCamel,
  };
  check('SDK CursorPage read the official data rows', firstPage.sdkDataLength > 0, firstPage);
  check(
    'SDK CursorPage read has_more from the body',
    typeof firstPage.sdkHasMore === 'boolean' && firstPage.sdkHasMore === firstPage.hasMore,
    firstPage,
  );
  check(
    'body emits has_more and hasMore consistently',
    typeof firstPage.hasMore === 'boolean' && firstPage.hasMore === firstPage.hasMoreCamel,
    firstPage,
  );

  // The SDK auto-paginates with the last `data[].id` (`itim_...`) as `after`.
  const sdkPaged = [];
  for await (const item of client.beta.agents.sessions.items.list(
    createdSessionId,
    { order: 'asc', limit: 2 },
    { headers: CONTRACT_HEADERS },
  )) {
    sdkPaged.push(item);
  }
  const fullDataIds = fullData.map((item) => item.id);
  check(
    'SDK auto-pagination yields every item-level row once',
    sdkPaged.length === fullData.length,
    { sdk: sdkPaged.length, data: fullData.length },
  );
  check(
    'SDK auto-pagination follows the data ids in order',
    sdkPaged.map((item) => item.id).join(',') === fullDataIds.join(','),
    { sdk: sdkPaged.map((item) => item.id), data: fullDataIds },
  );
  summary.items.sdkAutoPagination = {
    note: 'client.beta.agents.sessions.items.list 的 for-await 自动用 data[last].id 作为 after',
    count: sdkPaged.length,
    ids: sdkPaged.map((item) => item.id),
  };
}

export async function checkCancellationAndTurns({
  client, createdSessionId, afterFollowUp, TIMEOUT_MS, stubStats, sessionEvents, summary,
  createTurnId, followUpTurnId,
}) {
  // 6. deterministic cancellation path -------------------------------------
  // The stub streams slowly (`PERI_STUB_CHUNK_DELAY_MS`) so the driver can
  // cancel after the turn starts. The gateway folds a host cancel into
  // `turn.completed` with official status `cancelled`; the SDK reader must
  // observe the terminal instead of waiting forever or throwing.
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
  const cancelCompleted = findOfficial(cancelEvents, 'agent.session.turn.completed');
  const cancelIdle = findOfficial(cancelEvents, 'agent.session.idle');
  const cancelGatewayTurn = cancelEvents.find(
    (event) => isTurnFrame(event) && event.state === 'completed',
  );
  check('cancel stream carries turn.completed', Boolean(cancelCompleted), officialTypes(cancelEvents));
  assertTerminalTurnIds(cancelEvents, expectedCancelTurnId, 'cancel stream');
  check(
    'cancel request reached a terminal state',
    typeof cancelCompleted?.turn?.status === 'string'
      && (cancelCompleted.turn.status === 'completed' || cancelCompleted.turn.status === 'cancelled'),
    cancelCompleted?.turn?.status,
  );
  check('cancel stream ends with agent.session.idle', Boolean(cancelIdle), officialTypes(cancelEvents));
  check('cancelled session is idle', cancelIdle?.session?.status === 'idle', cancelIdle?.session?.status);
  check('cancel stream emitted no error frame', officialIndex(cancelEvents, 'error') === -1);
  check('cancel stream emitted no failure frame', officialIndex(cancelEvents, 'agent.session.failed') === -1);
  summary.cancelFrames = {
    turn_id: cancelCompleted?.turn_id,
    official_status: cancelCompleted?.turn?.status,
    gateway_stop_reason: cancelGatewayTurn?.stopReason ?? null,
    session_status: cancelIdle?.session?.status,
  };
  if (cancelCompleted?.turn?.status !== 'cancelled') {
    recordDifference(
      '真实 provider 流上的官方取消未以 cancelled 终止',
      { ...cancelTiming, officialStatus: cancelCompleted?.turn?.status, gatewayStopReason: cancelGatewayTurn?.stopReason ?? null },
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
      && persistedCancelStatus === cancelCompleted?.turn?.status,
    {
      persisted: persistedCancelStatus,
      stream: cancelCompleted?.turn?.status,
    },
  );
  recordDifference(
    'turn 的子 agent 与 usage',
    { agent_id: turns.map((turn) => turn.agent_id), subagent_id: turns.map((turn) => turn.subagent_id) },
    '本地运行时只有 root agent；agent_id 恒 root、subagent_id 恒 null。',
  );
  recordDifference(
    '模型 400 与 turn 终态',
    {
      probe: 'unknown [[tool:...]] directive -> stub HTTP 400',
      observed: 'ACP prompt 返回正常 stop reason，turn 以 completed 结束且无 assistant 输出',
    },
    'provider 400 未被网关折叠为 turn.failed；这是开发期观察，脚本改用确定性的 control=cancel 覆盖取消路径。',
  );

  return { cancelled, cancelRawGaps };
}
