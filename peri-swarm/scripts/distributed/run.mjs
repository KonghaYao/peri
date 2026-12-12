// Reproduce real cross-process behavior, using no test-only server endpoints.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { setTimeout as delay } from 'node:timers/promises';
import {
  peer, createBody, message, items, turns, maxWait, check, submit, settled, assertReply, waitForIdle, waitForRoute,
} from './sessions.mjs';
import { automationRaces } from './automation-races.mjs';
import {
  start, stop, cleanup, nodes, mode, healthy, poll, evidence,
  prompt, answer, started, gate, calls,
} from './fixture.mjs';

const [a, b = a] = nodes;
async function readUntil(stream, done) {
  const frames = [];
  for await (const event of stream) {
    assert.notEqual(event?.type, 'error');
    assert.ok(!('fromSeq' in event || 'toSeq' in event || event.type === 'gap'), 'unexpected gap');
    frames.push(event);
    if (done(event)) return frames;
  }
  throw new Error('stream ended before its asserted boundary');
}

async function streamingCreate() {
  await assert.rejects(b.api.sessions.create({
    ...createBody(), input: message('invalid-options'), stream: false,
    stream_options: { include_obfuscation: false },
  }), error => {
    assert.equal(error.status, 400);
    assert.equal(error.code, 'invalid_input');
    assert.equal(error.type, 'invalid_request_error');
    assert.equal(error.param, 'stream_options');
    assert.equal(error.error.details.field, 'stream_options');
    return true;
  });
  assert.equal(calls('invalid-options').length, 0);
  const stream = await a.api.sessions.create({
    ...createBody(), input: message('first'), stream: true, stream_options: { include_obfuscation: false },
  }, { signal: AbortSignal.timeout(maxWait) });
  stream.withResultCollection();
  const events = await readUntil(stream, e => e.type === 'agent.session.idle');
  const result = await stream.finalResult();
  assert.ok(events.every(e => e.obfuscation === undefined), 'stream opt-out must be honoured');
  assert.equal(result.output_text, answer('first'));
  assert.equal(result.messages.length, 1);
  assert.equal(result.turn.status, 'completed');
  const required = ['created', 'in_progress', 'turn.created', 'turn.in_progress', 'turn.output_text.done',
    'turn.completed', 'idle'].map(kind => 'agent.session.' + kind);
  const lifecycle = events.map(e => e.type).filter(kind => required.includes(kind));
  assert.deepEqual(lifecycle, required);
  const { id } = events[0].session;
  assert.equal(result.turn_id, (await settled(b, id, 0)).id);
  assertReply(await items(b, id), 'first');
  return { id, lifecycle, output: result.output_text, turn: result.turn_id };
}

async function race() {
  const key = randomUUID();
  const writers = Array.from({ length: 8 }, (_, i) => nodes[i % nodes.length]);
  const attempts = await Promise.all(writers.map(n =>
    n.api.sessions.create(createBody(), { headers: { 'Idempotency-Key': key } })));
  const [{ id, rootSessionId }] = attempts;
  assert.ok(id && rootSessionId);
  assert.equal(attempts.filter(s => s.created).length, 1);
  assert.ok(attempts.every(s => s.id === id && s.rootSessionId === rootSessionId));

  const open = gate('race');
  const input = randomUUID();
  const receipts = await Promise.all(writers.map(n => submit(n, id, input, 'race')));
  await started('race');
  assert.deepEqual(receipts.map(r => r.disposition).sort(), [...Array(7).fill('existing'), 'inserted']);
  await assert.rejects(submit(b, id, input, 'conflict'), { status: 409, code: 'input_conflict' });
  await assert.rejects(submit(a, id, randomUUID(), 'busy'), { status: 409, code: 'turn_in_progress' });
  const other = await b.api.sessions.create({ ...createBody(), input: message('independent') });
  assertReply(await items(a, other.id), 'independent');
  assert.equal((await turns(b, id))[0].status, 'in_progress');
  open();
  const turn = await settled(b, id, 0);
  assert.equal(turn.id, 'turn_input_' + input);
  assertReply(await items(a, id), 'race');
  assert.equal((await turns(b, id)).length, 1);
  return { id, rootSessionId, writers: writers.length, input, dispositions: receipts.map(r => r.disposition) };
}

async function disconnect() {
  const { id } = await a.api.sessions.create(createBody());
  const open = gate('reconnect');
  const stream = await b.api.sessions.events.stream(id, { signal: AbortSignal.timeout(maxWait) });
  const input = randomUUID();
  const receipt = await submit(a, id, input, 'reconnect');
  await started('reconnect');
  const prefix = await readUntil(stream, event => event.seq && event.itemId);
  const checkpoint = prefix.at(-1).seq;
  assert.equal(checkpoint, 1);
  assert.equal(receipt.lastItemSeq, checkpoint);
  stream.controller.abort();
  open();
  const turn = await settled(b, id, 0);
  const resumed = await a.api.sessions.events.stream(id, {
    headers: { 'Last-Event-ID': String(checkpoint) }, signal: AbortSignal.timeout(maxWait),
  });
  const frames = await readUntil(resumed, e => e.type === 'agent.session.idle');
  const seqs = frames.filter(e => e.itemId).map(e => e.seq);
  assert.deepEqual(seqs, [checkpoint + 1]);
  assert.equal(frames.find(e => e.type === 'agent.session.turn.completed')?.turn.id, turn.id);
  const pages = [];
  for await (const item of b.api.sessions.items.list(id, { limit: 1, order: 'asc' })) {
    pages.push(item);
    assert.ok(pages.length <= 2, 'pagination loop');
  }
  assertReply(pages, 'reconnect');
  assert.equal(pages[1].id, frames.find(e => e.itemId).itemId);
  return { id, checkpoint, seqs, turn: turn.id };
}

async function lostAck() {
  const { id } = await b.api.sessions.create(createBody());
  const key = randomUUID();
  const finish = gate('lost-ack');
  a.discard = key;
  await assert.rejects(submit(a, id, key, 'lost-ack'), error => {
    assert.equal(error.cause?.message, 'simulated lost acknowledgement');
    return true;
  });
  assert.equal(evidence.requests.at(-1).status, 202);
  await started('lost-ack');
  const receipt = await submit(b, id, key, 'lost-ack');
  assert.equal(receipt.disposition, 'existing');
  finish();
  await settled(a, id, 0);
  assertReply(await items(b, id), 'lost-ack');
  assert.equal((await turns(b, id)).length, 1);
  return { id, key, retry: receipt.disposition };
}

async function fanout() {
  const { id } = await a.api.sessions.create(createBody());
  const open = n => n.api.sessions.events.stream(id, { signal: AbortSignal.timeout(maxWait) });
  const subscriptions = [];
  try {
    for (let i = 0; i < 32; i++) subscriptions.push(await open(nodes[i % nodes.length]));
    await assert.rejects(open(b), error => {
      assert.equal(error.status, 503);
      assert.equal(error.error.details.reason, 'subscription_budget_exhausted');
      return true;
    });
    subscriptions.shift().controller.abort();
    const replacement = await poll('disconnected stream releases one slot', async () => {
      try { return await open(b); }
      catch (error) {
        if (error.error?.details?.reason !== 'subscription_budget_exhausted') throw error;
        return false;
      }
    }, 5000);
    subscriptions.push(replacement);
    await submit(a, id, randomUUID(), 'fanout');
    const frames = await Promise.all(subscriptions.map(s => readUntil(s, e => e.type === 'agent.session.idle')));
    const turn = await settled(b, id, 0);
    for (const batch of frames) {
      assert.equal(batch.find(e => e.type === 'agent.session.turn.completed')?.turn.id, turn.id);
      assert.deepEqual(batch.filter(e => e.itemId && Number.isInteger(e.seq)).map(e => e.seq), [1, 2]);
    }
    assertReply(await items(b, id), 'fanout');
    return { id, readers: frames.length, rejected: 503, reconnected: true };
  } finally {
    for (const stream of subscriptions) stream.controller.abort();
  }
}

async function cancel() {
  const { id } = await b.api.sessions.create(createBody());
  const release = gate('cancel');
  await submit(a, id, randomUUID(), 'cancel');
  await started('cancel');
  const key = randomUUID();
  assert.equal((await submit(b, id, key)).disposition, 'inserted');
  const cancelled = await settled(a, id, 0, 'cancelled');
  await poll('cancel closed provider socket', () => calls('cancel')[0].disconnected);
  release();
  await waitForIdle(a, id);
  const finish = gate('after-cancel');
  const nextKey = randomUUID();
  await submit(b, id, nextKey, 'after-cancel');
  await started('after-cancel');
  assert.equal((await submit(a, id, key)).disposition, 'existing');
  finish();
  const completed = await settled(b, id, nextKey);
  assert.notEqual(cancelled.id, completed.id);
  assertReply((await items(a, id)).slice(-2), 'after-cancel');
  return { id, statuses: [cancelled.status, completed.status] };
}

async function schedule() {
  const { id } = await a.api.sessions.create(createBody());
  const run_at = Math.floor(Date.now() / 1000) + 2;
  const spec = await b.api.automations.create({
    name: 'once-distributed', type: 'once', run_at,
    target: { type: 'existing_session', instructions: prompt('scheduled'), session_id: id },
  });
  const list = async n => (await n.api.automations.invocations.list(spec.id)).data;
  const occurrence = await poll('one scheduled delivery', async () => {
    const rows = await list(a);
    assert.ok(rows.length <= 1);
    return rows[0] && rows[0].status !== 'queued' && rows[0];
  });
  assert.equal(occurrence.status, 'completed', JSON.stringify(occurrence));
  assert.equal(occurrence.scheduled_at, run_at);
  assert.equal(occurrence.session_id, id);
  await settled(b, id, 0);
  await delay(500); // Leave both workers multiple ticks to observe the same schedule.
  assert.deepEqual(await list(b), [occurrence]);
  assert.equal((await turns(a, id)).length, 1);
  assert.equal((await a.api.automations.retrieve(spec.id)).status, 'completed');
  assertReply(await items(b, id), 'scheduled');
  return { id, automation: spec.id, invocation: occurrence.id, run_at };
}

async function frozenAgent() {
  const agent = await a.api.create({ model: 'stub-model', instructions: 'old policy', name: 'first' });
  const body = { environment: { type: 'none' }, agent_id: agent.id };
  const first = await b.api.sessions.create(body);
  assert.equal(first.agent.id, agent.id);
  assert.equal(first.agent.instructions, 'old policy');
  await a.api.update(agent.id, { instructions: 'new policy' });
  const second = await b.api.sessions.create(body);
  assert.equal(second.agent.instructions, 'new policy');
  await b.api.delete(agent.id);
  await assert.rejects(a.api.retrieve(agent.id), { status: 404 });
  const sessions = await a.api.sessions.list({ agent_id: agent.id });
  assert.deepEqual(sessions.data.map(s => s.id).sort(), [first.id, second.id].sort());
  assert.equal((await a.api.sessions.retrieve(first.id)).agent.instructions, 'old policy');
  await submit(a, first.id, randomUUID(), 'frozen');
  await settled(b, first.id, 0);
  assertReply(await items(b, first.id), 'frozen');
  return { agent: agent.id, first: first.id, second: second.id };
}

async function ownerLoss() {
  const { id, rootSessionId } = await a.api.sessions.create(createBody());
  const key = randomUUID();
  const release = gate('kill');
  await submit(b, id, key, 'kill');
  const call = await started('kill');
  const owner = nodes[call.node];
  const survivor = peer(owner);
  const old = (await turns(survivor, id))[0];
  assert.equal(old.status, 'in_progress');
  await stop(owner, 'SIGKILL');
  await poll('owner closed provider socket', () => call.disconnected);
  release();
  const before = performance.now();
  if (mode === 'mini') await start(owner);
  const { recovered, routingFailures } = await waitForRoute(survivor, id);
  const routeMs = Math.round(performance.now() - before);
  assert.equal(recovered.rootSessionId, rootSessionId);
  assert.equal((await submit(survivor, id, key, 'kill')).disposition, 'existing');
  assert.equal(calls('kill').length, 1, 'read and receipt replay must not start a second call');
  const resumeKey = randomUUID();
  await submit(survivor, id, resumeKey, 'resume');
  const resumed = await settled(survivor, id, resumeKey);
  assert.equal(calls('resume')[0].node, survivor.i);
  if (mode === 'cluster') await start(owner);
  const rows = await turns(owner, id);
  assert.equal(rows.length, 2);
  const interrupted = rows.find(t => t.id === old.id);
  assert.equal(interrupted?.status, 'failed');
  assert.ok(interrupted.error?.message);
  assert.equal(rows.find(t => t.id === resumed.id)?.status, 'completed');
  assert.equal((await owner.api.sessions.retrieve(id)).rootSessionId, rootSessionId);
  assertReply((await items(owner, id)).slice(-2), 'resume');
  assert.equal(calls('kill').length, 1, 'new input must not replay the interrupted model call');
  return { id, owner: owner.i, survivor: survivor.i, routeMs, routingFailures,
    old: old.id, error: interrupted.error.code, replacement: resumed.id };
}

async function measure(total, concurrency, prefix) {
  const durations = [];
  const roots = new Set();
  const write = async i => {
    const node = nodes[i % nodes.length];
    const key = `${prefix}-${i}`;
    const startTime = performance.now();
    const session = await node.api.sessions.create({ ...createBody(), input: message(key) });
    durations.push(performance.now() - startTime);
    assert.ok(session.rootSessionId);
    roots.add(session.rootSessionId);
    const other = peer(node);
    assertReply(await items(other, session.id), key);
    assert.deepEqual(calls(key)[0].tags, [key], 'unexpected conversation history');
    await waitForIdle(other, session.id);
    const deleted = await other.api.sessions.delete(session.id);
    assert.ok(deleted.deleted);
    await assert.rejects(node.api.sessions.retrieve(session.id), { status: 404 });
  };
  const startTime = performance.now();
  await Promise.all(Array.from({ length: concurrency }, async (_, worker) => {
    for (let i = worker; i < total; i += concurrency) await write(i);
  }));
  const elapsedMs = Math.round(performance.now() - startTime);
  assert.equal(roots.size, total);
  durations.sort((x, y) => x - y);
  const ms = q => Math.round(durations[Math.ceil(q * total) - 1]);
  return { total, concurrency, elapsedMs, createWithTurnMs: { p50: ms(0.5), p95: ms(0.95), max: ms(1) } };
}

async function pressure() {
  const total = Number(process.env.SWARM_TEST_SESSIONS ?? '24');
  assert.ok(Number.isInteger(total) && total >= 8 && total <= 1024);
  const serial = await measure(8, 1, 'serial');
  return { serial, ...await measure(total, 8, 'load') };
}

async function retirement() {
  const { id, rootSessionId } = await a.api.sessions.create(createBody());
  const before = a.snapshots.length;
  const snapshot = await poll('idle collection and stream cleanup', () => {
    const last = a.snapshots.at(-1);
    return a.snapshots.length > before && last.scheduling.resident_keys === 0
      && last.scheduling.live_hosts === 0 && last.close.idle_retired_total > 0
      && last.streams.subscribers === 0 && last.work.managed_tasks === 0 && last;
  }, 12000);
  await submit(a, id, randomUUID(), 'woke');
  await settled(a, id, 0);
  assert.equal((await a.api.sessions.retrieve(id)).rootSessionId, rootSessionId);
  assertReply(await items(a, id), 'woke');
  return { id, snapshot };
}

async function shutdown() {
  healthy();
  const { id } = await a.api.sessions.create(createBody());
  const streams = await Promise.all(nodes.map(n =>
    n.api.sessions.events.stream(id, { signal: AbortSignal.timeout(12000) })));
  const readers = streams.map(stream => stream[Symbol.asyncIterator]());
  // A heartbeat verifies the sockets are live, independently of response headers.
  await Promise.all(readers.map(async it => {
    const { done, value } = await it.next();
    assert.ok(!done && value?.lastItemSeq === 0);
  }));
  const draining = readers.map(async it => {
    while (true) {
      const { done, value } = await it.next();
      if (done) break;
      assert.ok(!value.itemId && !value.turn_id, 'shutdown fabricated durable data');
    }
  });
  await Promise.all([...nodes.map(n => stop(n)), ...draining]);
  const snapshots = nodes.map(n => n.shutdownSnapshot);
  for (const s of snapshots) {
    assert.equal(s.mode, mode);
    assert.equal(s.scheduling.live_hosts, 0);
    assert.equal(s.work.active_turns, 0);
    assert.equal(s.work.managed_tasks, 0);
    assert.equal(s.streams.subscribers, 0);
    assert.equal(s.close.stop_unconfirmed_total, 0);
  }
  assert.ok(evidence.calls.every(c => calls(c.key).length === 1), 'duplicate model calls');
  return snapshots;
}

try {
  await check('boot', async () => { await Promise.all(nodes.map(n => start(n))); healthy(); });
  await check('concurrent admission and isolation', race);
  await check('disconnect, resume and pagination', disconnect);
  await check('lost acknowledgement before SDK delivery', lostAck);
  await check('shared stream budget, release and fanout', fanout);
  await check('cancel and retry stale control', cancel);
  await check('one durable scheduled delivery', schedule);
  await check('immutable agent snapshot after registry update and deletion', frozenAgent);
  await check('kill active owner and recover', ownerLoss);
  await check('manual automation isolation and contention', () =>
    automationRaces({ a, b, message, settled, items, turns, assertReply }));
  await check('parallel turns and deletion', pressure);
  if (mode === 'mini') await check('idle collection and reattach', retirement);
  await check('SDK streaming create and finalResult', streamingCreate);
  await check('shutdown with no retained work', shutdown);
  evidence.passed = true;
} catch (error) {
  evidence.passed = false;
  evidence.error = { message: error.message, code: error.code, status: error.status };
  console.error(error.stack);
  process.exitCode = 1;
} finally {
  await cleanup();
  evidence.finished = new Date().toISOString();
  console.log(JSON.stringify(evidence, null, 2));
}
