#!/usr/bin/env node
// S9a1 end-to-end driver: the official `openai@7.73.0` Agents API against the
// local `peri-swarm` gateway (real PostgreSQL databases, Mini or Rivet,
// local deterministic model stub).
//
// Covered official methods:
//   1. create   POST /v1/agents/sessions   client.beta.agents.sessions.create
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
//   npm install --prefix /tmp/peri-s9a1-sdk openai@7.73.0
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
// Observed compatibility differences and measurement limits are recorded under
// `differences` and never asserted as correct.

import crypto from 'node:crypto';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  STUB_URL, TIMEOUT_MS, CONTRACT_HEADERS, checks, check, differences, recordDifference,
  assertNoRawGap, rawFrameSample, sleep, stubStats, summarizeItems, isSessionFrame,
  countFrames, officialTypes, findOfficial, officialIndex, collectStream,
  waitForSession, assertTurnStartOrder, assertTurnIdentity, assertTerminalTurnIds,
  assertAssistantFinal, assertOfficialItems,
} from './sdk_sessions/checks.mjs';
import { checkContinuation } from './sdk_sessions/follow_up.mjs';
import { checkPagination } from './sdk_sessions/items.mjs';
import { checkCancellation } from './sdk_sessions/cancel.mjs';

const require = createRequire(import.meta.url);

const BASE_URL = process.env.PERI_SWARM_BASE_URL ?? 'http://127.0.0.1:8080/v1';
const API_KEY = process.env.PERI_SWARM_API_KEY ?? '';
const MODEL = process.env.PERI_SWARM_MODEL ?? 'stub-model';
const SCRIPT_PATH = fileURLToPath(import.meta.url);
const REPO_ROOT = fileURLToPath(new URL('../..', import.meta.url));

function scriptSha256() {
  return crypto.createHash('sha256').update(fs.readFileSync(SCRIPT_PATH)).digest('hex');
}

function moduleHashes() {
  return Object.fromEntries(['checks', 'follow_up', 'items', 'cancel'].map((name) => {
    const url = new URL(`./sdk_sessions/${name}.mjs`, import.meta.url);
    return [name, crypto.createHash('sha256').update(fs.readFileSync(url)).digest('hex')];
  }).concat([['sdk_session_events', crypto.createHash('sha256').update(
    fs.readFileSync(new URL('./sdk_session_events.mjs', import.meta.url)),
  ).digest('hex')]]));
}

function gitParentCommit() {
  if (!fs.existsSync(path.join(REPO_ROOT, '.git'))) return null;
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
  const sourceArchive = !fs.existsSync(path.join(REPO_ROOT, '.git'));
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
      modulesAtStart: moduleHashes(),
      sha256AtEnd: null,
      sha256Stable: null,
    },
    git: {
      parentCommitAtStart,
      sourceArchive,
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
    '本用例用 agent.session.input.cancel 验证可控的取消路径，没有注入上游 400。',
  );

  const verificationCode = crypto.randomBytes(16).toString('hex');
  const initialInput = `Remember the verification code ${verificationCode} for our next turn. Acknowledge receipt.`;
  const followUp = 'What verification code did I give you? Reply with the code only.';

  // 1. create (official streaming create) -----------------------------------
  const createStarted = Date.now();
  const createStream = await client.beta.agents.sessions.create(
    {
      environment: { type: 'none' },
      agent: {
        model: MODEL,
        instructions: 'S9a1 local verification agent. Return the stub text unchanged.',
      },
      input: initialInput,
      stream: true,
      stream_options: { include_obfuscation: false },
    },
    { headers: CONTRACT_HEADERS },
  );
  summary.timings.createOpenMs = Date.now() - createStarted;
  // Collecting the result requires enabling the collector before iteration.
  createStream.withResultCollection();
  const create = await collectStream(
    createStream,
    (event) => event?.type === 'agent.session.idle'
      || event?.type === 'agent.session.failed'
      || event?.type === 'error',
    TIMEOUT_MS,
  );
  summary.timings.createStreamMs = Date.now() - createStarted;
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
  check('explicitly disabled stream obfuscation', create.events.every((event) => !('obfuscation' in event)));
  check('local gateway makes no billing claim',
    createdEvent?.session?.spend_control?.consumed === null
      && createdEvent.session.spend_control.limit === null);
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
  const getStarted = Date.now();
  const fetchedWait = await waitForSession(
    client,
    createdSessionId,
    (session) => session.state === 'idle' && session.status === 'idle',
  );
  const fetched = fetchedWait.session;
  summary.timings.retrieveMs = Date.now() - getStarted;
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
    '会话用量按有记录的调用汇总，桩模型不提供可用于结算的账单。',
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

  // 3. Official batch envelope: rejected without creating a turn ------------
  const rejectStarted = Date.now();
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
  summary.timings.batchRejectMs = Date.now() - rejectStarted;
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

  // 4. A fresh SDK client subscribes before posting to the existing session.
  const continuingClient = new OpenAI(clientOptions);
  const {
    sessionEvents, followUpTurnId, sseComplete, followUpTurn, afterFollowUp,
    followUpRun, followUpRawGaps, replayRun, replayRawGaps,
  } = await checkContinuation({
    summary, client, continuingClient, createdSessionId, verificationCode,
    followUp, fetched, initialStats, initialTurn,
  });
  await checkPagination({
    summary, client, createdSessionId, verificationCode, initialInput, followUp,
    createFinal, followUpTurnId, sseComplete, followUpTurn, afterFollowUp,
  });
  const { cancelled, cancelRawGaps } = await checkCancellation({
    summary, client, sessionEvents, createdSessionId, createTurnId, followUpTurnId, afterFollowUp,
  });

  // Evidence chain: the same script blob and git HEAD must hold across the run.
  summary.script.modulesAtEnd = moduleHashes();
  check('SDK driver modules are unchanged during the run',
    JSON.stringify(summary.script.modulesAtEnd) === JSON.stringify(summary.script.modulesAtStart));
  summary.script.sha256AtEnd = scriptSha256();
  summary.script.sha256Stable = summary.script.sha256AtEnd === summary.script.sha256AtStart;
  summary.git.parentCommitAtEnd = gitParentCommit();
  summary.git.parentCommitStable = typeof summary.git.parentCommitAtStart === 'string'
    && summary.git.parentCommitAtStart.length > 0
    && summary.git.parentCommitAtEnd === summary.git.parentCommitAtStart;
  check('script blob is unchanged during the run', summary.script.sha256Stable, {
    start: summary.script.sha256AtStart,
    end: summary.script.sha256AtEnd,
  });
  if (sourceArchive) {
    summary.git.parentCommitStable = null;
    check('archive run stayed independent of Git metadata',
      !fs.existsSync(path.join(REPO_ROOT, '.git')));
  } else {
    check('git parent commit is available and unchanged during the run', summary.git.parentCommitStable, {
      start: summary.git.parentCommitAtStart,
      end: summary.git.parentCommitAtEnd,
    });
  }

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
