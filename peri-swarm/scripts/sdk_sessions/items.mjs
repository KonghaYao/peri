import { isDeepStrictEqual } from 'node:util';
import { CONTRACT_HEADERS, summarizeItems } from '../sdk_session_events.mjs';
import { check, assertOfficialItems } from '../sdk_session_checks.mjs';

export async function checkPagination({
  summary, client, createdSessionId, verificationCode, initialInput, followUp,
  createFinal, followUpTurnId, sseComplete, followUpTurn, afterFollowUp,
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
