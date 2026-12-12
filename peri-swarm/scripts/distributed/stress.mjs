// Concurrent real prompts, not a benchmark of empty sessions. The provider
// sockets are kept open until the entire wave is observed in flight.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { setTimeout as delay } from 'node:timers/promises';
import {
  start, stop, cleanup, nodes, mode, healthy, poll, evidence, started, gate, calls,
} from './fixture.mjs';
import {
  peer, createBody, items, turns, check, submit, settled, assertReply, waitForIdle, waitForRoute,
} from './sessions.mjs';

const width = Number(process.env.SWARM_STRESS_WIDTH ?? 16);
const scenario = process.env.SWARM_STRESS_MODE ?? 'recovery';
const deleteOnly = scenario === 'delete';
const wrongReads = [];
const elapsed = t => Math.round(performance.now() - t);
const across = (rows, fn) => Promise.all(rows.map(fn));

function inspect(rows) {
  const placement = nodes.map(n => rows.filter(r => r.owner === n.i).length);
  for (const row of rows) {
    assert.equal(calls(row.key).length, 1);
    assert.deepEqual(row.call.tags, [row.key]);
    assert.ok(!row.call.disconnected && !row.call.answered, 'a blocked model call escaped the gate');
  }
  return placement;
}

async function prepare(number) {
  const before = performance.now();
  const sessions = await across(Array.from({ length: width }, (_, i) => i), async i => {
    const node = nodes[i % nodes.length];
    const { id, rootSessionId } = await node.api.sessions.create(createBody());
    assert.ok(rootSessionId);
    const key = `wave-${number}-${i}`;
    return { node, id, rootSessionId, key, input: randomUUID(), release: gate(key) };
  });
  assert.equal(new Set(sessions.map(r => r.rootSessionId)).size, width);
  const createMs = elapsed(before);
  const submitting = performance.now();
  await across(sessions, async r => {
    const receipt = await submit(peer(r.node), r.id, r.input, r.key);
    assert.equal(receipt.disposition, 'inserted');
    r.ackMs = elapsed(submitting);
  });
  const admissionMs = elapsed(submitting);
  await across(sessions, async r => {
    r.call = await started(r.key);
    r.owner = r.call.node;
    const row = (await turns(r.node, r.id))[0];
    assert.equal(row.id, 'turn_input_' + r.input);
    assert.equal(row.status, 'in_progress');
  });
  const placement = inspect(sessions);
  const timings = { createMs, admissionMs, allInFlightMs: elapsed(submitting) };
  return { sessions, placement, timings };
}

async function verifyNormal(r, node) {
  const row = await settled(node, r.id, r.input);
  assert.equal(row.usage?.model_calls, 1);
  assert.equal((await turns(node, r.id)).length, 1);
  assertReply(await items(node, r.id), r.key);
  await waitForIdle(node, r.id);
}

async function deleteAll(rows) {
  const results = {};
  await across(rows, async r => {
    assert.equal((await peer(r.node).api.sessions.delete(r.id)).deleted, true);
    // Acknowledged deletes must be visible immediately, including during
    // Rivet actor destruction. Never retry or hide a transient 502.
    const readers = deleteOnly ? [r.node, peer(r.node), r.node, peer(r.node)] : [r.node];
    await across(readers, async node => {
      const response = await node.api.sessions.retrieve(r.id).then(
        () => ({ status: 200 }), error => error);
      const status = response.status ?? 'transport';
      results[status] = (results[status] ?? 0) + 1;
      if (status !== 404 || response.code !== 'unknown_agent') {
        wrongReads.push({ id: r.id, node: node.i, status, code: response.code });
      }
    });
  });
  return results;
}

async function normal(number) {
  const { sessions, placement, timings } = await prepare(number);
  const before = performance.now();
  // Cross the configured Mini idle deadline while all prompts are held.
  if (number === 1) await delay(2300);
  await across(sessions, async r => {
    const receipt = await submit(r.node, r.id, r.input, r.key);
    assert.equal(receipt.disposition, 'existing');
  });
  assert.deepEqual(inspect(sessions), placement);
  const heldMs = elapsed(before);
  const releasing = performance.now();
  sessions.forEach(r => r.release());
  await across(sessions, r => verifyNormal(r, r.node));
  const completionMs = elapsed(releasing);
  const readsAfterDelete = await deleteAll(sessions);
  return { width, placement, ...timings, heldMs, completionMs,
    duplicateReceipts: width, completed: width, deleted: width, readsAfterDelete };
}

async function crash() {
  const { sessions, placement, timings } = await prepare(3);
  const victim = nodes[placement.indexOf(Math.max(...placement))];
  const survivor = peer(victim);
  const lost = sessions.filter(r => r.owner === victim.i);
  const kept = sessions.filter(r => r.owner !== victim.i);
  assert.ok(lost.length > 0);
  if (mode === 'cluster') assert.ok(kept.length > 0, 'no concurrent turn on the surviving replica');
  const shutdown = performance.now();
  await stop(victim, 'SIGKILL');
  await poll('every killed call closed its socket', () => lost.every(r => r.call.disconnected));
  assert.ok(kept.every(r => !r.call.disconnected));
  sessions.forEach(r => r.release());
  const closedMs = elapsed(shutdown);

  // Never send a write while route ownership is uncertain. Let surviving
  // turns finish in parallel with the bounded read probes for lost keys.
  const stillRunning = async () => {
    await across(kept, r => verifyNormal(r, survivor));
    return kept.length ? elapsed(shutdown) : null;
  };
  const reacquire = async () => {
    if (mode === 'mini') await start(victim);
    return across(lost, async r => {
      const { recovered, routingFailures } = await waitForRoute(survivor, r.id);
      assert.equal(recovered.rootSessionId, r.rootSessionId);
      return { id: r.id, nextRouteMs: elapsed(shutdown), routingFailures };
    });
  };
  const [survivorsSettledMs, probes] = await Promise.all([stillRunning(), reacquire()]);
  await across(lost, async r => {
    const duplicate = await submit(survivor, r.id, r.input, r.key);
    assert.equal(duplicate.disposition, 'existing');
    assert.equal(calls(r.key).length, 1);
    r.replacement = 'new-' + r.key;
    r.retryInput = randomUUID();
    assert.equal((await submit(survivor, r.id, r.retryInput, r.replacement)).disposition, 'inserted');
    await settled(survivor, r.id, r.retryInput);
    assert.equal(calls(r.replacement)[0].node, survivor.i);
  });
  if (mode === 'cluster') await start(victim);
  const outcomes = await across(lost, async r => {
    const rows = await turns(victim, r.id);
    assert.equal(rows.length, 2);
    const failed = rows.find(t => t.id === 'turn_input_' + r.input);
    assert.equal(failed.status, 'failed');
    assert.ok(failed.error?.message);
    const replacement = rows.find(t => t.id === 'turn_input_' + r.retryInput);
    assert.equal(replacement.status, 'completed');
    assert.equal((await victim.api.sessions.retrieve(r.id)).rootSessionId, r.rootSessionId);
    assertReply((await items(victim, r.id)).slice(-2), r.replacement);
    assert.equal(calls(r.key).length, 1);
    return { id: r.id, root: r.rootSessionId, old: failed.id, next: replacement.id };
  });
  return { width, placement, ...timings, killedReplica: victim.i, closedMs, survivorsSettledMs,
    unaffected: kept.length, interrupted: lost.length, recovered: outcomes.length, probes, outcomes };
}

async function stopNonOwner() {
  const { id, rootSessionId } = await nodes[0].api.sessions.create(createBody());
  const release = gate('rolling');
  const key = randomUUID();
  await submit(nodes[1], id, key, 'rolling');
  const owner = nodes[(await started('rolling')).node];
  const ingress = peer(owner);
  const stream = await ingress.api.sessions.events.stream(id, { signal: AbortSignal.timeout(12000) });
  const it = stream[Symbol.asyncIterator]();
  const { lastItemSeq } = (await it.next()).value;
  assert.equal(lastItemSeq, 1);
  const observeDrain = async () => {
    while (!(await it.next()).done) { /* wait for transport EOF */ }
  };
  await Promise.all([observeDrain(), stop(ingress)]);
  assert.ok(!calls('rolling')[0].disconnected, 'non-owner shutdown interrupted the model');
  assert.equal((await turns(owner, id))[0].status, 'in_progress');
  release();
  await settled(owner, id, key);
  await start(ingress);
  assert.equal((await ingress.api.sessions.retrieve(id)).rootSessionId, rootSessionId);
  assertReply(await items(ingress, id), 'rolling');
  return { id, stoppedIngress: ingress.i, uninterruptedOwner: owner.i, lastItemSeq };
}

try {
  assert.ok(Number.isInteger(width) && width >= 8 && width <= 32, 'choose 8 to 32 active prompts');
  assert.ok(['delete', 'recovery'].includes(scenario));
  Object.assign(evidence, { scenario, width, wrongReads });
  await check('boot', async () => { await Promise.all(nodes.map(n => start(n))); healthy(); });
  if (deleteOnly) {
    for (let n = 1; n <= 6; n++) await check('concurrent reads after delete ' + n, () => normal(n + 1));
  } else {
    await check('held across idle deadline', () => normal(1));
    await check('second full wave after deletion', () => normal(2));
    await check('kill the busiest replica with all prompts blocked', crash);
    if (mode === 'cluster') await check('drain the non-owner while streaming', stopNonOwner);
  }
  healthy();
  await check('stop', async () => {
    await Promise.all(nodes.map(n => stop(n)));
    for (const n of nodes) {
      const snapshot = n.shutdownSnapshot;
      assert.equal(snapshot.work.active_turns, 0);
      assert.equal(snapshot.work.waiting_init, 0);
      assert.equal(snapshot.scheduling.live_hosts, 0);
      assert.equal(snapshot.work.managed_tasks, 0);
      assert.equal(snapshot.streams.subscribers, 0);
      assert.equal(snapshot.close.stop_unconfirmed_total, 0);
    }
  });
  assert.deepEqual(wrongReads, [], 'non-404 or wrong API code after successful deletion');
  assert.equal(new Set(evidence.calls.map(c => c.key)).size, evidence.calls.length);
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
