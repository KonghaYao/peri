#!/usr/bin/env node
// S9a1 end-to-end driver: the official `openai@7.60.0` Agents API against the
// local `peri-swarm` gateway (real Loom session/state databases, real Rivet
// engine, local deterministic model stub).
//
// Covered official methods:
//   1. create   POST /v1/agents/sessions?stream=true   client.beta.agents.sessions.create
//   2. get      GET  /v1/agents/sessions/{id}          client.beta.agents.sessions.retrieve
//   3. event    POST /v1/agents/sessions/{id}/events   client.beta.agents.sessions.events.create
//   4. events   GET  /v1/agents/sessions/{id}/events   client.beta.agents.sessions.events.stream
//   5. items    GET  /v1/agents/sessions/{id}/items    client.beta.agents.sessions.items.list
//   6. turns    GET  /v1/agents/sessions/{id}/turns    client.beta.agents.sessions.turns.list
//
// The follow-up uses one official message event with an Idempotency-Key. The
// SDK's asResponse() exposes the HTTP 202 and the gateway receipt. A replay
// with the same key must leave both the item log and model call count stable.
// The answer must recall the code supplied only on the first turn. An SDK
// reconnect with Last-Event-ID then reads the follow-up from a saved item seq.
//
// Official event coverage asserted in the create stream and the follow-up
// stream: `agent.session.created` first frame, the
// `session.in_progress` -> `turn.created` -> `turn.in_progress` start order,
// assistant `turn.item.done` with `phase=final_answer` and non-empty
// `output_text`, `turn.completed`, `agent.session.idle`. A deterministic
// `agent.session.input.cancel` probe against a slow stub stream asserts that the
// cancellation request is accepted and the stream still reaches a terminal
// without throwing. Cancellation is folded into
// `turn.completed(status="cancelled")` by contract; the real host behavior is
// recorded under `differences` instead of being asserted as cancelled.
//
// Requirements (no dependency is vendored in this repository):
//   npm install --prefix /tmp/peri-s9a1-sdk openai@7.60.0
//   NODE_PATH=/tmp/peri-s9a1-sdk/node_modules node peri-swarm/scripts/sdk_sessions_e2e.mjs
//
// Environment:
//   PERI_SWARM_BASE_URL   default http://127.0.0.1:8080/v1
//   PERI_SWARM_API_KEY    deployment bearer key (required)
//   PERI_SWARM_MODEL      default stub-model
//   PERI_MODEL_STUB_URL   default http://127.0.0.1:9496
//   PERI_E2E_TIMEOUT_MS   default 180000
//   PERI_E2E_OUTPUT_PATH  optional: write the run JSON to this path
//   PERI_E2E_RAW_PATH     optional: write every raw SSE frame to this path
//   PERI_E2E_CONTRACT_SELF_TEST
//                         `clean` exits 0, `gap` exits 1; proves the raw-gap
//                         assertion fails the subprocess without a live stack
//
// Exit code 0 only when every assertion in `assertions` passes. The JSON
// summary on stdout is the evidence record; no credential is ever printed.
// Observed gaps (for example `usage` is always null) are recorded under
// `differences` and never asserted as correct.

import crypto from 'node:crypto';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { isDeepStrictEqual } from 'node:util';
import {
  CONTRACT_HEADERS, assertAssistantFinal, assertNoRawGap, assertOfficialItems,
  assertTerminalTurnIds, assertTurnIdentity, assertTurnStartOrder, check, checks, collectStream,
  countFrames, differences, eventBelongsToTurn, findOfficial, isGapFrame, isHeartbeat, isItemFrame,
  isOfficialEvent, isSessionFrame, isTurnFrame, itemText, officialEventTurnId, officialIndex,
  officialTypes, rawFrameSample, recordDifference, summarizeItems, turnTerminalReached,
  waitForSession,
} from './sdk_session_events.mjs';
import {
  checkRejectedBatch, checkItemPaging, checkCancellationAndTurns,
} from './sdk_session_checks.mjs';

const require = createRequire(import.meta.url);

const BASE_URL = process.env.PERI_SWARM_BASE_URL ?? 'http://127.0.0.1:8080/v1';
const API_KEY = process.env.PERI_SWARM_API_KEY ?? '';
const MODEL = process.env.PERI_SWARM_MODEL ?? 'stub-model';
const STUB_URL = process.env.PERI_MODEL_STUB_URL ?? 'http://127.0.0.1:9496';
const TIMEOUT_MS = Number(process.env.PERI_E2E_TIMEOUT_MS ?? '180000');
const SCRIPT_PATH = fileURLToPath(import.meta.url);
const REPO_ROOT = fileURLToPath(new URL('../..', import.meta.url));

function scriptSha256() {
  return crypto.createHash('sha256').update(fs.readFileSync(SCRIPT_PATH)).digest('hex');
}

function helperHashes() {
  return Object.fromEntries(['sdk_session_events.mjs', 'sdk_session_checks.mjs'].map((name) => {
    const bytes = fs.readFileSync(new URL(name, import.meta.url));
    return [name, crypto.createHash('sha256').update(bytes).digest('hex')];
  }));
}

function gitParentCommit() {
  try {
    return execFileSync('git', ['rev-parse', 'HEAD'], {
      cwd: REPO_ROOT,
      encoding: 'utf8',
    }).trim();
  } catch {
    return null;
  }
}

function sdkVersion() {
  const entry = require.resolve('openai');
  const raw = fs.readFileSync(path.join(path.dirname(entry), 'package.json'), 'utf8');
  return JSON.parse(raw).version;
}

async function stubStats(signal) {
  const response = await fetch(`${STUB_URL}/__stats`, { signal });
  if (!response.ok) throw new Error(`model stub /__stats returned ${response.status}`);
  return response.json();
}

let summary = null;

async function main() {
  if (!API_KEY) {
    console.error('PERI_SWARM_API_KEY is required');
    process.exit(2);
  }
  const OpenAI = require('openai');
  const version = sdkVersion();
  const scriptShaAtStart = scriptSha256();
  const parentCommitAtStart = gitParentCommit();
  summary = {
    sdk: { package: 'openai', version },
    baseUrl: BASE_URL,
    model: MODEL,
    stubUrl: STUB_URL,
    startedAt: new Date().toISOString(),
    timings: {},
    script: {
      path: SCRIPT_PATH,
      sha256AtStart: scriptShaAtStart,
      sha256AtEnd: null,
      helpersAtStart: helperHashes(),
      sha256Stable: null,
    },
    git: {
      parentCommitAtStart,
      parentCommitAtEnd: null,
      parentCommitStable: null,
    },
    evidence: {
      outputPath: process.env.PERI_E2E_OUTPUT_PATH ?? null,
      rawFramesPath: process.env.PERI_E2E_RAW_PATH ?? null,
    },
  };

  const clientOptions = {
    baseURL: BASE_URL,
    apiKey: API_KEY,
    maxRetries: 0,
    timeout: TIMEOUT_MS,
  };
  const client = new OpenAI(clientOptions);

  // A fresh stub counter makes the deterministic reply index repeatable.
  const reset = await fetch(`${STUB_URL}/__reset`, { method: 'POST' });
  check('model stub reset', reset.ok, { status: reset.status });
  const stubAtStart = await stubStats();
  recordDifference(
    '模型 stub 的失败注入能力',
    { directives: stubAtStart.directives },
    'stub 没有独立失败开关；未知 [[tool:<name>]] 指令会返回 400，但真实 host 将其折叠为 completed 空 turn（见末尾差异）。取消路径使用 agent.session.input.cancel。',
  );

  const verificationCode = crypto.randomBytes(16).toString('hex');
  const initialInput = `Remember the verification code ${verificationCode} for our next turn. Acknowledge receipt.`;
  const followUp = 'What verification code did I give you? Reply with the code only.';

  // 1. create (official streaming create) -----------------------------------
  const createStarted = performance.now();
  const createStream = await client.beta.agents.sessions.create(
    {
      environment: { type: 'none' },
      agent: {
        model: MODEL,
        instructions: 'S9a1 local verification agent. Return the stub text unchanged.',
      },
      input: initialInput,
      stream: true,
    },
    { headers: CONTRACT_HEADERS },
  );
  summary.timings.createOpenMs = performance.now() - createStarted;
  // Collecting the result requires enabling the collector before iteration.
  createStream.withResultCollection();
  const create = await collectStream(
    createStream,
    (event) => event?.type === 'agent.session.idle'
      || event?.type === 'agent.session.failed'
      || event?.type === 'error',
    TIMEOUT_MS,
  );
  summary.timings.createStreamMs = performance.now() - createStarted;
  summary.createStream = {
    eventCount: create.events.length,
    eventTypes: countFrames(create.events),
    officialTypes: officialTypes(create.events),
    outcome: create.outcome,
    error: create.error?.message ?? null,
  };
  check('create stream reached a terminal official frame', create.outcome === 'terminal', {
    outcome: create.outcome,
    error: create.error?.message ?? null,
  });
  const createRawGaps = assertNoRawGap(create.events, 'create stream (raw)');
  summary.createStream.rawGapCount = createRawGaps.length;
  summary.createStream.rawGapFrames = createRawGaps;
  summary.createStream.rawFrameSamples = rawFrameSample(create.events);

  // The official create stream's first frame is the session identity.
  const createdEvent = create.events[0];
  check(
    'create stream first frame is agent.session.created',
    createdEvent?.type === 'agent.session.created',
    { first: createdEvent, eventTypes: summary.createStream.eventTypes },
  );
  const createdSessionId = createdEvent?.session?.id;
  check(
    'agent.session.created carries the session id',
    typeof createdSessionId === 'string' && createdSessionId.length > 0,
    createdEvent?.session,
  );
  check(
    'agent.session.created object is agent.session',
    createdEvent?.session?.object === 'agent.session',
    createdEvent?.session?.object,
  );
  check(
    'agent.session.created created_at is Unix seconds',
    Number.isInteger(createdEvent?.session?.created_at) && createdEvent.session.created_at > 1_600_000_000,
    createdEvent?.session?.created_at,
  );
  check(
    'agent.session.created carries the requested environment',
    createdEvent?.session?.environment?.type === 'none',
    createdEvent?.session?.environment,
  );

  // The gateway's own `session` frame carries the persisted projection.
  const sessionFrame = create.events.find(isSessionFrame);
  check('create stream carries the custom session frame', Boolean(sessionFrame), summary.createStream.eventTypes);
  check('custom session frame reports created=true', sessionFrame?.created === true, sessionFrame?.created);
  check('custom session frame id matches the created event', sessionFrame?.id === createdSessionId, {
    frame: sessionFrame?.id,
    created: createdSessionId,
  });
  check('custom session frame logicalId matches the session id', sessionFrame?.logicalId === createdSessionId);
  check('create environment.type=none', sessionFrame?.environment?.type === 'none', sessionFrame?.environment);
  check('create agent.model is the requested model', sessionFrame?.agent?.model === MODEL, sessionFrame?.agent?.model);
  check(
    'create carried the instructions',
    String(sessionFrame?.agent?.instructions ?? '').includes('S9a1'),
    sessionFrame?.agent?.instructions,
  );
  check(
    'custom session frame exposes created_at as Unix seconds',
    Number.isInteger(sessionFrame?.created_at) && sessionFrame.created_at > 1_600_000_000,
    sessionFrame?.created_at,
  );
  check(
    'custom session frame exposes last_active_at as Unix seconds',
    Number.isInteger(sessionFrame?.last_active_at) && sessionFrame.last_active_at >= sessionFrame.created_at,
    { created_at: sessionFrame?.created_at, last_active_at: sessionFrame?.last_active_at },
  );
  check(
    'custom session frame omits the old camelCase time fields',
    sessionFrame?.createdAt === undefined && sessionFrame?.lastActivityAt === undefined,
    { createdAt: sessionFrame?.createdAt, lastActivityAt: sessionFrame?.lastActivityAt },
  );
  summary.session = {
    id: sessionFrame?.id,
    logicalId: sessionFrame?.logicalId,
    rootSessionId: sessionFrame?.rootSessionId,
    object: sessionFrame?.object,
    created: sessionFrame?.created,
    state: sessionFrame?.state,
    status: sessionFrame?.status,
    lastItemSeqAtCreate: sessionFrame?.lastItemSeq,
    created_at: sessionFrame?.created_at,
    last_active_at: sessionFrame?.last_active_at,
    environment: sessionFrame?.environment,
    agent: sessionFrame?.agent,
  };

  assertTurnStartOrder(create.events, 'create stream');
  const createTurnId = assertTurnIdentity(create.events, 'create stream');
  assertTerminalTurnIds(create.events, createTurnId, 'create stream');
  const createFinal = assertAssistantFinal(create.events, 'create stream');
  const createCompleted = findOfficial(create.events, 'agent.session.turn.completed');
  check(
    'create stream reports a completed turn',
    createCompleted?.turn?.status === 'completed',
    createCompleted?.turn,
  );
  check(
    'create stream completed turn id matches the start frames',
    createCompleted?.turn?.id === createTurnId,
    { completed: createCompleted?.turn?.id, created: createTurnId },
  );
  const createIdle = findOfficial(create.events, 'agent.session.idle');
  check('create stream ends with agent.session.idle', Boolean(createIdle), officialTypes(create.events));
  check('create idle session id matches', createIdle?.session?.id === createdSessionId);
  check(
    'agent.session.idle carries the requested environment',
    createIdle?.session?.environment?.type === 'none',
    createIdle?.session?.environment,
  );
  check('create stream emitted no failure frame', officialIndex(create.events, 'agent.session.failed') === -1);
  check('create stream emitted no error frame', officialIndex(create.events, 'error') === -1);

  // SDK result collection over the same create stream. `finalResult()` fails
  // when the expected terminal/idle order or the assistant item is missing.
  let createResult = null;
  let createResultError = null;
  if (createIdle !== undefined) {
    try {
      createResult = await createStream.finalResult();
    } catch (resultError) {
      createResultError = resultError;
    }
  }
  check('SDK finalResult() returned the create turn', Boolean(createResult), {
    error: createResultError?.message ?? null,
  });
  check(
    'SDK finalResult output_text matches the assistant item',
    createResult?.output_text === createFinal.text,
    { sdk: createResult?.output_text, item: createFinal.text },
  );
  check('SDK finalResult turn id matches', createResult?.turn_id === createTurnId, {
    sdk: createResult?.turn_id,
    events: createTurnId,
  });
  check('SDK finalResult collected one final message', (createResult?.messages ?? []).length === 1, {
    messages: createResult?.messages?.length,
  });
  summary.createStream.finalResult = createResult === null
    ? null
    : {
        output_text: createResult.output_text,
        turn_id: createResult.turn_id,
        status: createResult.turn?.status,
        messages: createResult.messages.length,
        message_ids: createResult.messages.map((message) => message.id),
      };
  summary.createStream.assistantItemDone = {
    itemId: createFinal.item?.id,
    turnId: createFinal.event?.turn_id,
    phase: createFinal.item?.phase,
    output_index: createFinal.event?.output_index,
    text: createFinal.text,
  };

  // 2. get ------------------------------------------------------------------
  const getStarted = performance.now();
  const fetchedWait = await waitForSession(
    client,
    createdSessionId,
    (session) => session.state === 'idle' && session.status === 'idle',
  );
  const fetched = fetchedWait.session;
  summary.timings.retrieveMs = performance.now() - getStarted;
  summary.statusSettle = {
    note: 'agent.session.idle 在 turn lease 释放前发出；紧随其后的 GET 可能短暂看到 in_progress',
    settleMs: fetchedWait.settleMs,
    observed: fetchedWait.observed,
  };
  check('get status settles to idle', fetchedWait.settleMs !== null, fetchedWait.observed);
  recordDifference(
    'agent.session.idle 与 GET status 的时序',
    { settleMs: fetchedWait.settleMs, observed: fetchedWait.observed },
    'idle 帧在 turn lease 释放前发出；紧随其后的 GET 可能短暂返回 in_progress。脚本轮询至稳定并记录窗口。',
  );
  summary.retrieved = {
    id: fetched.id,
    rootSessionId: fetched.rootSessionId,
    state: fetched.state,
    status: fetched.status,
    lastItemSeq: fetched.lastItemSeq,
    cwd: fetched.cwd,
    created_at: fetched.created_at,
    last_active_at: fetched.last_active_at,
    environment: fetched.environment,
  };
  check('get returns the same session', fetched.id === createdSessionId, { got: fetched.id });
  check(
    'get keeps the root session id',
    typeof fetched.rootSessionId === 'string'
      && fetched.rootSessionId.length > 0
      && fetched.rootSessionId === sessionFrame?.rootSessionId,
    { fetched: fetched.rootSessionId ?? null, sessionFrame: sessionFrame?.rootSessionId ?? null },
  );
  check('get reports idle', fetched.state === 'idle', fetched.state);
  check('get reports the official idle status', fetched.status === 'idle', fetched.status);
  check(
    'get sees the create-turn items',
    fetched.lastItemSeq >= (sessionFrame?.lastItemSeq ?? 0) + 1,
    { fetched: fetched.lastItemSeq, atCreate: sessionFrame?.lastItemSeq },
  );
  check('get keeps the requested model', fetched.agent?.model === MODEL);
  check(
    'get exposes created_at as Unix seconds',
    Number.isInteger(fetched.created_at) && fetched.created_at > 1_600_000_000,
    fetched.created_at,
  );
  check(
    'get exposes last_active_at as Unix seconds',
    Number.isInteger(fetched.last_active_at) && fetched.last_active_at >= fetched.created_at,
    { created_at: fetched.created_at, last_active_at: fetched.last_active_at },
  );
  check(
    'get omits the old camelCase time fields',
    fetched.createdAt === undefined && fetched.lastActivityAt === undefined,
    { createdAt: fetched.createdAt, lastActivityAt: fetched.lastActivityAt },
  );
  recordDifference(
    '会话 usage',
    { session_usage: fetched.usage ?? null },
    '网关不做 token 记账，官方 AgentSession.usage 恒为 null；这里是记录差异，不是通过断言。',
  );

  // Initial items (asc) prove the first answer is in the log. `data` is the
  // official CursorPage view: one last row per item.
  const initialPage = await client.beta.agents.sessions.items.list(
    createdSessionId,
    { order: 'asc', limit: 100 },
    { headers: CONTRACT_HEADERS },
  );
  check('items page object is list', initialPage.body?.object === 'list', initialPage.body?.object);
  check('items page carries the logical id', initialPage.body?.logicalId === createdSessionId);
  check(
    'items page exposes boolean has_more and hasMore',
    typeof initialPage.body?.has_more === 'boolean' && typeof initialPage.body?.hasMore === 'boolean',
    { has_more: initialPage.body?.has_more, hasMore: initialPage.body?.hasMore },
  );
  check(
    'items page answers has_more and hasMore consistently',
    initialPage.body.has_more === initialPage.body.hasMore,
    { has_more: initialPage.body.has_more, hasMore: initialPage.body.hasMore },
  );
  check(
    'SDK CursorPage parsed the official data rows',
    Array.isArray(initialPage.data) && initialPage.data.length > 0,
    { sdkData: initialPage.data?.length, bodyData: initialPage.body?.data?.length },
  );
  const initialItems = initialPage.body?.items ?? [];
  const initialDataShape = assertOfficialItems(initialPage.body, 'initial items');
  const initialComplete = initialItems.find((row) => row.kind === 'message' && row.payload?.complete === true);
  check('first answer is a complete message item', Boolean(initialComplete), summarizeItems(initialItems));
  const initialOfficial = initialDataShape.data.find((item) => item.id === initialComplete?.itemId);
  check('first answer projects into the same official turn as SSE', initialOfficial?.type === 'message'
    && initialOfficial.role === 'assistant' && initialOfficial.phase === 'final_answer'
    && initialOfficial.status === 'completed' && initialOfficial.turn_id === createFinal.event?.turn_id
    && initialOfficial.content[0]?.text === initialComplete?.payload?.text, initialOfficial);
  check(
    'first answer item is persisted as final_answer',
    initialComplete?.payload?.phase === 'final_answer',
    { phase: initialComplete?.payload?.phase, outputIndex: initialComplete?.payload?.outputIndex },
  );
  check('first answer item output_index is 0', initialComplete?.payload?.outputIndex === 0, initialComplete?.payload?.outputIndex);
  check(
    'item view id mirrors itemId',
    typeof initialComplete?.id === 'string'
      && typeof initialComplete?.itemId === 'string'
      && initialComplete.id === initialComplete.itemId,
    { id: initialComplete?.id, itemId: initialComplete?.itemId },
  );
  const initialStats = await stubStats();
  const initialTurn = initialStats.turns.find(
    (turn) => turn.kind === 'final' && turn.lastUserText === initialInput,
  );
  check('model stub saw the initial input', Boolean(initialTurn), initialStats.turns);
  check('first answer acknowledged the verification code', createFinal.text === 'stub-code-saved', createFinal.text);
  check('first answer text equals the stub reply', initialComplete?.payload?.text === initialTurn.reply, {
    item: initialComplete?.payload?.text,
    stub: initialTurn.reply,
  });
  summary.initialTurn = {
    stubReply: initialTurn.reply,
    stubLastUserText: initialTurn.lastUserText,
    itemSeq: initialComplete?.seq,
    itemId: initialComplete?.itemId,
    deltaCount: initialItems.filter((item) => item.payload?.delta === true).length,
    dataCount: initialDataShape.data.length,
    items: summarizeItems(initialItems),
  };

  await checkRejectedBatch({
    client, createdSessionId, summary, stubStats, initialStats, fetched,
  });

  // 4. A fresh SDK client subscribes before posting to the existing session.
  const continuingClient = new OpenAI(clientOptions);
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
    '网关不做 token 记账，官方 turn 的 usage 恒为 null；这里是记录差异。',
  );
  recordDifference(
    'item.added.output_index',
    { output_index: userAdded?.output_index ?? null },
    '当前只有 turn.item.done 携带 output_index；item.added 仍为 null。',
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
  const replayStream = await sessionEvents.stream(createdSessionId, {
    headers: { ...CONTRACT_HEADERS, 'Last-Event-ID': String(checkpoint) },
  });
  const replayRun = await collectStream(
    replayStream,
    (event) => turnTerminalReached(event, followUpTurnId) || isGapFrame(event),
    TIMEOUT_MS,
  );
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

  await checkItemPaging({
    client, createdSessionId, afterFollowUp, summary, followUpTurn, initialInput, createFinal,
    followUp, followUpTurnId, verificationCode, sseComplete,
  });

  const { cancelled, cancelRawGaps } = await checkCancellationAndTurns({
    client, createdSessionId, afterFollowUp, TIMEOUT_MS, stubStats, sessionEvents, summary,
    createTurnId, followUpTurnId,
  });

  // Evidence chain: the same script blob and git HEAD must hold across the run.
  summary.script.sha256AtEnd = scriptSha256();
  summary.script.sha256Stable = summary.script.sha256AtEnd === summary.script.sha256AtStart;
  summary.script.helpersAtEnd = helperHashes();
  check('session helpers are unchanged during the run',
    isDeepStrictEqual(summary.script.helpersAtStart, summary.script.helpersAtEnd), {
      start: summary.script.helpersAtStart,
      end: summary.script.helpersAtEnd,
    });
  summary.git.parentCommitAtEnd = gitParentCommit();
  summary.git.parentCommitStable = typeof summary.git.parentCommitAtStart === 'string'
    && summary.git.parentCommitAtStart.length > 0
    && summary.git.parentCommitAtEnd === summary.git.parentCommitAtStart;
  check('script blob is unchanged during the run', summary.script.sha256Stable, {
    start: summary.script.sha256AtStart,
    end: summary.script.sha256AtEnd,
  });
  check('git parent commit is available and unchanged during the run', summary.git.parentCommitStable, {
    start: summary.git.parentCommitAtStart,
    end: summary.git.parentCommitAtEnd,
  });

  summary.ok = true;
  summary.exitCode = 0;
  summary.assertions = checks;
  summary.assertionCount = checks.length;
  summary.differences = differences;
  summary.rawFrameCounts = {
    create: create.events.length,
    followUp: followUpRun.events.length,
    reconnect: replayRun.events.length,
    cancel: cancelled.events.length,
  };
  summary.rawGapCounts = {
    create: createRawGaps.length,
    followUp: followUpRawGaps.length,
    reconnect: replayRawGaps.length,
    cancel: cancelRawGaps.length,
  };
  summary.finishedAt = new Date().toISOString();

  if (summary.evidence.rawFramesPath) {
    fs.writeFileSync(
      summary.evidence.rawFramesPath,
      `${JSON.stringify(
        {
          script: summary.script,
          git: summary.git,
          create: create.events,
          followUp: followUpRun.events,
          reconnect: replayRun.events,
          cancel: cancelled.events,
        },
        null,
        2,
      )}\n`,
    );
  }
  if (summary.evidence.outputPath) {
    fs.writeFileSync(summary.evidence.outputPath, `${JSON.stringify(summary, null, 2)}\n`);
  }
  return summary;
}

// Contract self-test for the raw-gap assertion. The e2e path uses the same
// helper; this mode proves a gap frame exits non-zero without needing a live
// stack or credentials. `clean` exits 0, `gap` exits 1.
const selfTestMode = process.env.PERI_E2E_CONTRACT_SELF_TEST;
if (selfTestMode !== undefined) {
  try {
    if (selfTestMode === 'clean') {
      assertNoRawGap([{ type: 'heartbeat', lastItemSeq: 1 }], 'self-test');
    } else if (selfTestMode === 'gap') {
      assertNoRawGap([{ fromSeq: 3, toSeq: 4 }], 'self-test');
    } else {
      throw new Error(`unknown self-test mode: ${selfTestMode}`);
    }
    process.stdout.write(`${JSON.stringify({ ok: true, mode: selfTestMode, checks })}\n`);
    process.exit(0);
  } catch (error) {
    process.stdout.write(
      `${JSON.stringify({ ok: false, mode: selfTestMode, error: error?.message ?? String(error), checks })}\n`,
    );
    process.exit(1);
  }
}

main()
  .then((summary) => {
    process.stdout.write(`${JSON.stringify(summary, null, 2)}\n`, () => process.exit(0));
  })
  .catch((error) => {
    const failure = `${JSON.stringify(
      {
        ok: false,
        exitCode: 1,
        error: error?.message ?? String(error),
        checks,
        differences,
        partialSummary: summary,
      },
      null,
      2,
    )}\n`;
    process.stdout.write(failure, () => process.exit(1));
  });
