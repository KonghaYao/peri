import assert from 'node:assert/strict';
import test from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { collectStream, CONTRACT_HEADERS, waitForSession } from './sdk_session_events.mjs';

const clientWith = (retrieve) => ({ beta: { agents: { sessions: { retrieve } } } });
const pending = { state: 'idle', status: 'in_progress', lastItemSeq: 8 };
const idle = { ...pending, status: 'idle' };
const settled = (value) => value.status === 'idle';

test('a timed out stream cannot mutate evidence or dispatch late callbacks', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const gate = Promise.withResolvers();
  const delivered = [];
  let closed = false;
  const stream = {
    controller: new AbortController(),
    async *[Symbol.asyncIterator]() {
      try {
        yield 1;
        await gate.promise; // an in-flight read may still finish after abort
        yield 2;
      } finally {
        closed = true;
      }
    },
  };
  const read = collectStream(stream, (value) => value === 2, 500, (value) => delivered.push(value));
  await setImmediate();
  t.mock.timers.tick(500);
  const result = await read;
  assert.equal(stream.controller.signal.aborted, true);
  gate.resolve();
  await setImmediate();
  assert.equal(closed, true);
  assert.deepEqual(result, { outcome: 'timeout', events: [1], error: null });
  assert.deepEqual(delivered, [1]);
});

test('terminal success waits for iterator cleanup and cancels the deadline', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  let closed = false;
  const stream = {
    controller: new AbortController(),
    async *[Symbol.asyncIterator]() {
      try {
        yield 'end';
        yield 'unexpected';
      } finally {
        await setImmediate();
        closed = true;
      }
    },
  };
  const result = await collectStream(stream, (value) => value === 'end', 500);
  t.mock.timers.tick(500);
  assert.equal(closed, true);
  assert.equal(stream.controller.signal.aborted, false);
  assert.deepEqual(result, { outcome: 'terminal', events: ['end'], error: null });
});

test('a stream error retains earlier frames and is never treated as a timeout', async () => {
  const error = new Error('disconnected');
  async function* events() { yield 'first'; throw error; }
  const result = await collectStream(events(), () => false, 1000);
  assert.deepEqual(result, { outcome: 'error', events: ['first'], error });
});

test('the projection deadline aborts a stuck first request even if the SDK ignores abort', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  let signal;
  const client = clientWith((id, options) => {
    assert.equal(id, 'session');
    assert.deepEqual(options.headers, CONTRACT_HEADERS);
    signal = options.signal;
    return new Promise(() => {});
  });
  const read = waitForSession(client, 'session', settled, 500);
  const rejected = assert.rejects(read, /session.*timed out.*500/i);
  t.mock.timers.tick(500);
  await setImmediate();
  assert.equal(signal?.aborted, true);
  await rejected;
});

test('a late projection cannot turn a timeout with partial observations into success', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const late = Promise.withResolvers();
  let calls = 0;
  const client = clientWith(() => (++calls === 1 ? pending : late.promise));
  const read = waitForSession(client, 's', settled, 500);
  await setImmediate();
  t.mock.timers.tick(50);
  await setImmediate();
  assert.equal(calls, 2);
  t.mock.timers.tick(500);
  late.resolve(idle);
  const result = await read;
  assert.equal(result.settleMs, null);
  assert.equal(result.session, pending);
  assert.deepEqual(result.observed.map(({ status }) => status), ['in_progress']);
});

test('projection polling observes the transition and propagates real request errors', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  let calls = 0;
  const read = waitForSession(clientWith(() => (++calls === 1 ? pending : idle)), 's', settled);
  await setImmediate();
  t.mock.timers.tick(50);
  const result = await read;
  assert.equal(result.session, idle);
  assert.ok(result.settleMs >= 0);
  assert.deepEqual(result.observed.map(({ status }) => status), ['in_progress', 'idle']);
  const broken = clientWith(async () => { throw new Error('bad credentials'); });
  await assert.rejects(waitForSession(broken, 's', settled), /bad credentials/);
});
