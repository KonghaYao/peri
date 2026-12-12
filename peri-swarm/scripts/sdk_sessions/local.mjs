// Run against disposable PostgreSQL databases provided by with-swarm.sh.
// Never pass database credentials or a real provider key to the model stub.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { fileURLToPath } from 'node:url';
import {
  apiKey, cleanup, evidence, freePort, nodes, poll, start, stop,
} from '../distributed/fixture.mjs';

const path = name => fileURLToPath(new URL(`../${name}.mjs`, import.meta.url));
const [gateway] = nodes;
let stub;
try {
  const port = await freePort();
  const origin = `http://127.0.0.1:${port}`;
  stub = spawn(process.execPath, [path('local_model_stub')], {
    env: { PERI_STUB_PORT: String(port), PERI_STUB_CHUNK_DELAY_MS: '160' },
    stdio: 'ignore',
  });
  await poll('local model stub', async () => {
    assert.equal(stub.exitCode, null, 'local model stub failed');
    try {
      return (await fetch(`${origin}/__stats`, { signal: AbortSignal.timeout(1000) })).ok;
    } catch {
      return false;
    }
  });
  await start(gateway, { modelBaseURL: `${origin}/v1` });
  const driver = spawn(process.execPath, [path('sdk_sessions_e2e')], {
    env: {
      PATH: process.env.PATH, NODE_PATH: process.env.NODE_PATH,
      PERI_SWARM_API_KEY: apiKey, PERI_SWARM_BASE_URL: `${gateway.origin}/v1`,
      PERI_MODEL_STUB_URL: origin, PERI_E2E_TIMEOUT_MS: '30000',
    },
    stdio: ['ignore', 'pipe', 'inherit'],
    timeout: 120000,
  });
  let output = '';
  driver.stdout.setEncoding('utf8');
  driver.stdout.on('data', chunk => { output += chunk; });
  const [code, signal] = await once(driver, 'close');
  // Wait for shutdown before reporting a successful run.
  await stop(gateway);
  assert.equal(signal, null, 'SDK driver exceeded its deadline or received a signal');
  const result = JSON.parse(output);
  assert.equal(result.sdk?.version ?? result.partialSummary?.sdk?.version, evidence.sdk);
  assert.equal(code, result.exitCode);
  if (code === 0) assert.equal(result.ok, true);
  result.fixture = {
    mode: evidence.mode, node: evidence.node, gatewaySha256: evidence.sha256,
    provider: 'local_model_stub', environment: 'none',
  };
  process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
  process.exitCode = code;
} finally {
  if (stub?.exitCode === null) stub.kill('SIGTERM');
  await cleanup();
}
