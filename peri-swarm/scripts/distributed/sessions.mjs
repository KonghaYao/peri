// Shared client calls and invariants for the contract and pressure runs.
import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';
import { nodes, mode, poll, evidence, prompt, answer, calls } from './fixture.mjs';

const peer = node => nodes.find(n => n !== node) ?? node;
const createBody = () => ({ environment: { type: 'none' }, agent: { model: 'stub-model' } });
const message = key => [{ type: 'message', role: 'user', content: [{ type: 'input_text', text: prompt(key) }] }];
const maxWait = 30000;
const turns = async (node, id) => (await node.api.sessions.turns.list(id, { order: 'asc' })).data;
const items = async (node, id) => (await node.api.sessions.items.list(id, { order: 'asc' })).data;
const terminal = ['cancelled', 'completed', 'failed'];

async function check(name, fn) {
  const before = performance.now();
  const entry = { name, requestStart: evidence.requests.length, callStart: evidence.calls.length };
  evidence.cases.push(entry);
  console.error(`running ${mode} / ${name}`);
  try {
    entry.observed = await fn();
    entry.passed = true;
  } finally {
    entry.ms = Math.round(performance.now() - before);
    entry.requestEnd = evidence.requests.length;
    entry.callEnd = evidence.calls.length;
  }
}

async function submit(node, id, inputKey, textKey = null) {
  const event = textKey === null
    ? { type: 'agent.session.input.cancel' }
    : { type: 'agent.session.input.message', input: message(textKey) };
  const response = await node.api.sessions.events.create(id, {
    'Idempotency-Key': inputKey, events: [event],
  }).asResponse();
  assert.equal(response.status, 202);
  const receipt = await response.json();
  assert.equal(receipt.accepted, true);
  assert.equal(receipt.inputId, inputKey);
  return receipt;
}

async function settled(node, id, input, expected = 'completed') {
  const turn = await poll(`terminal turn ${id}/${input}`, async () => {
    // Several turns can start in the same second. The tie-breaker on the
    // wire is the turn ID, which need not match insertion order.
    const rows = await turns(node, id);
    const row = input === 0 ? rows[0] : rows.find(t => t.id === 'turn_input_' + input);
    return terminal.includes(row?.status) && row;
  }, maxWait);
  assert.equal(turn.status, expected, JSON.stringify(turn));
  assert.equal(turn.session_id, id);
  return turn;
}

function assertReply(rows, key) {
  assert.deepEqual(rows.map(row => [row.role, row.content.map(c => c.text).join('')]), [
    ['user', prompt(key)], ['assistant', answer(key)],
  ]);
  assert.equal(rows[0].turn_id, rows[1].turn_id);
  assert.equal(calls(key).length, 1);
}

// Terminal turn persistence can precede release of the in-process turn
// lease. Check both projections before mutating, without retrying a write.
export async function waitForIdle(node, id) {
  const before = performance.now();
  await poll('session idle ' + id, async () => {
    const { state, status } = await node.api.sessions.retrieve(id);
    if (state === 'idle' && status === 'idle') return true;
    (evidence.pendingIdle ??= []).push({
      id, state, status, elapsedMs: Math.round(performance.now() - before),
    });
    return false;
  }, 5000);
}

async function waitForRoute(survivor, id) {
  // Only the read probe can be retried during Rivet reassignment. Writes
  // have maxRetries=0, and model receipts reveal execution on both sockets.
  let routingFailures = 0;
  const recovered = await poll('route to new activation', async () => {
    try { return await survivor.api.sessions.retrieve(id, { timeout: 5000 }); }
    catch (error) {
      if (![502, 503, 504].includes(error.status) &&
        error.constructor.name !== 'APIConnectionTimeoutError') throw error;
      routingFailures++;
      await delay(400);
      return false;
    }
  }, 65000);
  return { recovered, routingFailures };
}

export { peer, createBody, message, items, turns, maxWait, check, submit, settled, assertReply, waitForRoute };
