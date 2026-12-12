// Real gateway processes, identical Agent configuration, one recording socket
// per gateway. The socket which receives a turn identifies its initial owner.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { once } from 'node:events';
import fs from 'node:fs';
import http from 'node:http';
import { createRequire } from 'node:module';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { StringDecoder } from 'node:string_decoder';
import { setTimeout as delay } from 'node:timers/promises';
import { stripVTControlCharacters } from 'node:util';

const require = createRequire(import.meta.url);
const OpenAI = require('openai');
const sdk = JSON.parse(fs.readFileSync(path.join(path.dirname(require.resolve('openai')), 'package.json'))).version;
const host = '127.0.0.1';
export const apiKey = randomUUID();
const machine = randomUUID();
const binary = path.resolve(process.env.SWARM_TEST_BINARY ?? 'target/debug/peri-swarm');
const original = fs.statSync(binary);
const binaryHash = createHash('sha256');
for await (const bytes of fs.createReadStream(binary)) binaryHash.update(bytes);

export const mode = process.argv[2];
assert.ok(['mini', 'cluster'].includes(mode), 'Usage: node run.mjs mini|cluster');
export const evidence = {
  mode, sdk, node: process.version, started: new Date().toISOString(),
  sha256: binaryHash.digest('hex'),
  model: 'gated local OpenAI Chat Completions stub', environment: 'none',
  lifecycle: [], requests: [], calls: [], cases: [],
};

export async function poll(label, observe, budget = 15000) {
  const end = performance.now() + budget;
  do {
    const result = await observe();
    if (result) return result;
    await delay(55);
  } while (performance.now() < end);
  throw new Error(`deadline exceeded: ${label}`);
}

async function listen(server) {
  server.listen(0, host);
  await once(server, 'listening');
  return server.address().port;
}

export async function freePort() {
  const socket = net.createServer();
  const port = await listen(socket);
  await new Promise(resolve => socket.close(resolve));
  return port;
}

const gates = new Map();
const errors = [];
export function gate(key) {
  assert.ok(!gates.has(key));
  const { promise, resolve } = Promise.withResolvers();
  gates.set(key, promise);
  return () => { resolve(); gates.delete(key); };
}
export const calls = key => evidence.calls.filter(c => c.key === key);
export const started = key => poll(`provider ${key}`, () => calls(key)[0]);
export const prompt = key => `Probe [[swarm:${key}]]`;
export const answer = key => `answer-${key}`;
function record(node) {
  return http.createServer(async (req, res) => {
    try {
      assert.equal(req.method, 'POST');
      assert.equal(req.url, '/v1/chat/completions');
      let raw = '';
      for await (const bytes of req) raw += bytes;
      const body = JSON.parse(raw);
      assert.equal(body.model, 'stub-model');
      assert.equal(body.stream, true);
      const messages = body.messages.filter(m => m.role === 'user');
      const tags = messages.flatMap(m => [...JSON.stringify(m.content).matchAll(/\[\[swarm:([a-z0-9-]+)\]\]/g)].map(m => m[1]));
      const key = tags.at(-1);
      assert.ok(key, 'missing probe marker');
      const call = { node, key, tags, ordinal: evidence.calls.length + 1 };
      evidence.calls.push(call);
      const id = `chatcmpl-test-${call.ordinal}`;
      const send = (delta, finish_reason = null) => res.write(`data: ${JSON.stringify({
        id, object: 'chat.completion.chunk', choices: [{ index: 0, delta, finish_reason }],
      })}\n\n`);
      res.writeHead(200, { 'Content-Type': 'text/event-stream', 'x-request-id': id });
      send({ role: 'assistant' });
      const held = gates.get(key);
      if (held) {
        // Gates open on an explicit assertion boundary, never on a timer.
        // Detection of socket teardown is separate evidence for cancellation.
        await Promise.race([held, new Promise(resolve => res.once('close', resolve))]);
        if (res.destroyed) { call.disconnected = true; return; }
      }
      send({ content: 'answer-' });
      await delay(10);
      if (res.destroyed) { call.disconnected = true; return; }
      send({ content: key });
      send({}, 'stop');
      res.end('data: [DONE]\n\n');
      call.answered = true;
    } catch (error) {
      errors.push(error);
      res.destroy();
    }
  });
}

const workspace = fs.mkdtempSync(path.join(os.tmpdir(), 'peri-distributed-'));
export const nodes = Array.from({ length: mode === 'mini' ? 1 : 2 }, (_, i) => ({
  i, server: record(i), snapshots: [], generation: 0,
}));

function config(node, modelBaseURL) {
  const env = {};
  for (const key of ['PATH', 'LD_LIBRARY_PATH', 'PERI_SWARM_SESSION_STORE', 'PERI_SWARM_STATE_STORE']) {
    if (process.env[key]) env[key] = process.env[key];
  }
  const databases = ['PERI_SWARM_SESSION_STORE', 'PERI_SWARM_STATE_STORE'].map(k => new URL(env[k]));
  assert.ok(databases.every(url => url.protocol === 'postgresql:' && url.hostname === host && !url.search));
  assert.notEqual(databases[0].pathname, databases[1].pathname);
  if (mode === 'cluster') {
    const tokenEnv = process.env.PERI_SWARM_RIVET_TOKEN_ENV;
    for (const key of ['PERI_SWARM_RIVET_ENDPOINT', 'PERI_SWARM_RIVET_NAMESPACE',
      'PERI_SWARM_RIVET_POOL', 'PERI_SWARM_RIVET_TOKEN_ENV', tokenEnv]) {
      if (key && process.env[key]) env[key] = process.env[key];
    }
    assert.equal(new URL(env.PERI_SWARM_RIVET_ENDPOINT).hostname, host);
    env.PERI_SWARM_RIVET_ENGINE_SPAWN = 'never';
  }
  return {
    ...env, HOME: workspace, TMPDIR: workspace, NO_PROXY: host, NO_COLOR: '1',
    RIVET__TELEMETRY__ENABLED: 'false', SENTRY_DSN: '', OTEL_SDK_DISABLED: 'true',
    HTTP_PROXY: 'http://127.0.0.1:1', HTTPS_PROXY: 'http://127.0.0.1:1',
    // Exercise the gateway's default selective log filter. Both the signal
    // handler and database closers must still be visible after SQL notices.
    TOKIO_WORKER_THREADS: '3',
    PERI_SWARM_BIND: `${host}:${node.port}`, PERI_SWARM_API_KEY: apiKey,
    PERI_SWARM_WORKSPACE_ROOT: workspace, PERI_SWARM_MACHINE_ID: machine,
    PERI_SWARM_MODEL: 'stub-model', PERI_SWARM_STATS_INTERVAL_SECS: '1',
    PERI_SWARM_SESSION_IDLE_SECS: '2', PERI_SWARM_AUTOMATION_TICK_MS: '150',
    PERI_SWARM_SSE_HEARTBEAT_MS: '300',
    PERI_SWARM_SETTINGS_JSON: JSON.stringify({ config: {
      active_alias: 'sonnet', meta_harness: { SessionTitle: false, Prediction: false },
      providers: [{ id: 'local-stub', type: 'openai', apiKey: 'stub-only',
        baseUrl: modelBaseURL }],
      profiles: { sonnet: { provider: 'local-stub', model: 'stub-model' } },
    } }),
  };
}

// A regular file per generation and descriptor keeps the final line readable
// after the child exits. Only structured sample fields survive cleanup.
function captureLog(stream, index, generation) {
  const file = path.join(workspace, `gateway-${index}-${generation}.${stream}`);
  const writer = fs.openSync(file, 'wx', 0o600);
  const reader = fs.openSync(file, 'r');
  const decoder = new StringDecoder('utf8');
  let pending = '';
  const read = (consume, final) => {
    const bytes = fs.readFileSync(reader);
    const data = pending + (final ? decoder.end(bytes) : decoder.write(bytes));
    const lines = data.split('\n');
    pending = final ? '' : lines.pop();
    for (const line of lines) if (line) consume(line, stream);
    if (final) fs.closeSync(reader);
  };
  return { writer, read };
}

export async function start(node, options = {}) {
  assert.ok(!node.child);
  const current = fs.statSync(binary);
  assert.ok(current.ino === original.ino && current.mtimeMs === original.mtimeMs,
    'the gateway binary changed during the run');
  let { modelBaseURL } = options;
  if (modelBaseURL) {
    const url = new URL(modelBaseURL);
    assert.ok(url.protocol === 'http:' && url.hostname === host && url.port && url.pathname === '/v1'
      && !url.username && !url.password && !url.search && !url.hash, 'a separate stub must use http://127.0.0.1:PORT/v1');
    modelBaseURL = url.href;
  } else {
    if (!node.server.listening) await listen(node.server);
    modelBaseURL = `http://${host}:${node.server.address().port}/v1`;
  }
  node.port = await freePort();
  node.origin = `http://${host}:${node.port}`;
  const args = mode === 'mini' ? ['--mini'] : [];
  const generation = ++node.generation;
  const env = config(node, modelBaseURL);
  const captures = ['stdout', 'stderr'].map(name => captureLog(name, node.i, generation));
  const child = spawn(binary, args, { env, cwd: workspace, stdio: ['ignore', ...captures.map(c => c.writer)] });
  for (const c of captures) fs.closeSync(c.writer);
  node.child = child;
  node.snapshots = [];
  node.shutdownSnapshot = undefined;
  const lifecycle = { node: node.i, generation, pid: child.pid, port: node.port, recentSamples: [], shutdownEvents: [] };
  evidence.lifecycle.push(lifecycle);
  const readSample = (raw, stream) => {
    const line = stripVTControlCharacters(raw);
    if (line.endsWith(' INFO shutdown signal received')) lifecycle.shutdownEvents.push('signal');
    if (line.endsWith(' INFO swarm state store closed')) lifecycle.shutdownEvents.push('state_closed');
    if (line.endsWith(' INFO remote Peri session store closed')) lifecycle.shutdownEvents.push('session_closed');
    const match = line.match(/(\{"report_version":1,.*\})/);
    if (match) {
      try {
        const snapshot = JSON.parse(match[1]);
        node.snapshots.push(snapshot);
        lifecycle.lastPhase = line.match(/phase="?([a-z]+)/)?.[1];
        if (lifecycle.lastPhase === 'shutdown') {
          assert.equal(node.shutdownSnapshot, undefined, 'duplicate shutdown snapshot');
          node.shutdownSnapshot = snapshot;
          lifecycle.shutdownEvents.push('snapshot');
        }
        lifecycle.recentSamples.push({
          stream, phase: lifecycle.lastPhase, reported: line.match(/\d{4}-\d\d-\d\dT[\d:.]+Z/)?.[0],
          index: Number(line.match(/snapshots=(\d+)/)?.[1]), received: new Date().toISOString(),
          hosts: snapshot.scheduling.live_hosts, turns: snapshot.work.active_turns,
          tasks: snapshot.work.managed_tasks, subscribers: snapshot.streams.subscribers,
        });
        if (lifecycle.recentSamples.length > 3) lifecycle.recentSamples.shift();
      } catch (error) { errors.push(error); }
    } else if (process.env.SWARM_TEST_VERBOSE && / (WARN|ERROR) /.test(line)) {
      console.error(`[gateway ${node.i}]`, line.replaceAll(apiKey, '[redacted]'));
    }
  };
  const readLogs = final => {
    for (const c of captures) c.read(readSample, final);
  };
  const timer = setInterval(() => readLogs(false), 200);
  node.closed = new Promise(resolve => child.on('close', (code, signal) => {
    clearInterval(timer);
    readLogs(true);
    const peak = read => {
      const values = node.snapshots.map(read).filter(Number.isFinite);
      return values.length ? Math.max(...values) : null;
    };
    Object.assign(lifecycle, {
      code, signal, samples: node.snapshots.length,
      finalPhase: node.shutdownSnapshot ? 'shutdown' : lifecycle.lastPhase,
      finalSnapshot: node.shutdownSnapshot ?? node.snapshots.at(-1),
      sampledHigh: {
        rssBytes: peak(s => s.process.rss_bytes), fds: peak(s => s.process.fds),
        activeTurns: peak(s => s.work.active_turns), stateConnections: peak(s => s.pools.state_store?.size),
      },
    });
    resolve({ code, signal });
  }));
  child.on('error', error => errors.push(error));
  await poll('gateway health', async () => {
    if (child.exitCode !== null || child.signalCode !== null || errors.length) {
      throw errors[0] ?? new Error(`gateway ${node.i} exited before ready (code ${child.exitCode})`);
    }
    try {
      const response = await fetch(`${node.origin}/healthz`, { signal: AbortSignal.timeout(750) });
      return response.ok && (await response.json()).status === 'ok';
    } catch { return false; }
  }, 30000);
  const client = new OpenAI({
    apiKey, baseURL: `${node.origin}/v1`, maxRetries: 0, timeout: 12000,
    defaultHeaders: { 'x-peri-swarm-expect': '1' },
    fetch: async (url, options) => {
      const before = performance.now();
      const entry = { node: node.i, generation, method: options.method, path: new URL(url).pathname };
      evidence.requests.push(entry);
      const response = await fetch(url, options).catch(error => {
        entry.ms = Math.round(performance.now() - before);
        entry.transport = error.name;
        throw error;
      });
      entry.status = response.status;
      entry.ms = Math.round(performance.now() - before);
      assert.equal(response.headers.get('x-peri-swarm-contract'), '1');
      if (!response.ok) {
        const problem = (await response.clone().json()).error;
        entry.code = problem.code;
        entry.reason = problem.details?.reason;
        if (process.env.SWARM_TEST_VERBOSE && response.status >= 500) {
          console.error('[gateway error]', node.i, entry.path, problem);
        }
      }
      if (node.discard && new Headers(options.headers).get('idempotency-key') === node.discard) {
        node.discard = null;
        entry.discarded = true;
        await response.body.cancel();
        throw new Error('simulated lost acknowledgement');
      }
      return response;
    },
  });
  node.api = client.beta.agents;
}

export async function stop(node, signal = 'SIGTERM') {
  const child = node.child;
  if (!child) return;
  const lifecycle = evidence.lifecycle.findLast(s => s.node === node.i);
  lifecycle.stopRequested = new Date().toISOString();
  assert.ok(child.kill(signal), 'gateway exited before stop');
  const timer = setTimeout(() => child.kill('SIGKILL'), 40000);
  const actual = await node.closed;
  lifecycle.stopObserved = new Date().toISOString();
  clearTimeout(timer);
  node.child = null;
  assert.deepEqual(actual, signal === 'SIGKILL' ? { code: null, signal } : { code: 0, signal: null });
  if (signal === 'SIGTERM') {
    assert.equal(lifecycle.finalPhase, 'shutdown', 'missing shutdown snapshot');
    assert.deepEqual(lifecycle.shutdownEvents, ['signal', 'snapshot', 'state_closed', 'session_closed']);
  }
}

export function healthy() {
  if (errors.length) throw errors[0];
  for (const node of nodes) {
    assert.ok(node.child && node.child.exitCode === null && node.child.signalCode === null);
  }
}

export async function cleanup() {
  await Promise.all(nodes.map(async n => {
    if (n.child) { n.child.kill('SIGKILL'); await n.closed; }
    if (n.server.listening) {
      n.server.close();
      n.server.closeAllConnections();
    }
  }));
  fs.rmSync(workspace, { recursive: true, force: true });
}
