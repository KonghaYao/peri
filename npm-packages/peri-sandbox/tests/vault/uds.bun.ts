/**
 * Bun-only end-to-end checks for the private vault Unix socket.
 *
 * Run with `bun dist/tests/vault/uds.bun.js`. This file deliberately does not
 * use node:test because the listener depends on `Bun.serve({unix})`; plain
 * assertions keep the script portable to the Bun runtime used in production.
 */
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { chmodSync, existsSync, lstatSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { createConnection } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import type { SandboxInstance, StartSandboxOptions } from '../../src/instance/types.js';
import { SwarmError } from '../../src/swarm/errors.js';
import { startSwarmVault } from '../../src/swarm/main.js';
import { SwarmManager } from '../../src/swarm/manager.js';
import { createSwarmRequestHandler } from '../../src/swarm/server.js';
import { VAULT_RUNTIME_HEADER, startVaultServer } from '../../src/swarm/vault-server.js';
import { buildCredentialEnv, encodeVaultFrame, type CompiledVaultPlan } from '../../src/vault/credentials.js';
import { VaultRuntime } from '../../src/vault/runtime.js';
import { FakeSandboxInstance, createFakeStarter } from '../swarm/harness.js';

const MARKER = crypto.randomUUID();
const TOKEN = crypto.randomUUID();
const ENV_ID = 'env_vlt_uds_1';
const OPERATION = 'op_uds_1';
const RESERVATION = { operationId: 'reserve_uds_1', sessionId: 'sess_uds_1', rootId: 'root_uds_1' };
const PLAN = { credentials: [{ name: 'TOKEN_A', networking: 'limited' as const, allowedHosts: ['api.example.com'] }] };

interface HttpResponse {
  status: number;
  headers: Record<string, string>;
  body: Buffer;
}

/** Minimal HTTP/1.1 client over a Unix socket; Bun has no built-in UDS fetch client here. */
function request(
  socketPath: string,
  options: { method?: string; path: string; headers?: Record<string, string>; body?: Uint8Array },
): Promise<HttpResponse> {
  const method = options.method ?? 'GET';
  const body = options.body === undefined ? undefined : Buffer.from(options.body);
  return new Promise<HttpResponse>((resolve, reject) => {
    const socket = createConnection({ path: socketPath });
    const chunks: Buffer[] = [];
    socket.on('connect', () => {
      const headers: string[] = [
        `${method} ${options.path} HTTP/1.1`,
        'host: localhost',
        'connection: close',
        ...Object.entries(options.headers ?? {}).map(([name, value]) => `${name}: ${value}`),
      ];
      if (body !== undefined) headers.push(`content-length: ${body.byteLength}`);
      socket.write(`${headers.join('\r\n')}\r\n\r\n`);
      if (body !== undefined) socket.write(body);
    });
    socket.on('data', (chunk: Buffer) => chunks.push(Buffer.from(chunk)));
    socket.on('error', reject);
    socket.on('end', () => {
      try {
        const raw = Buffer.concat(chunks);
        const separator = raw.indexOf('\r\n\r\n');
        if (separator < 0) throw new Error('malformed HTTP response from vault socket');
        const head = raw.subarray(0, separator).toString('latin1').split('\r\n');
        const statusLine = head.shift() ?? '';
        const status = Number(statusLine.split(' ')[1]);
        const parsedHeaders: Record<string, string> = {};
        for (const line of head) {
          const index = line.indexOf(':');
          if (index < 0) continue;
          parsedHeaders[line.slice(0, index).trim().toLowerCase()] = line.slice(index + 1).trim();
        }
        const length = Number(parsedHeaders['content-length'] ?? '0');
        const payload = raw.subarray(separator + 4);
        if (Number.isSafeInteger(length) && length >= 0 && length !== payload.byteLength && length > 0)
          throw new Error('HTTP response content-length does not match the payload');
        resolve({ status, headers: parsedHeaders, body: payload });
      } catch (error) {
        reject(error);
      }
    });
  });
}

function authorized(headers: Record<string, string> = {}): Record<string, string> {
  return { authorization: `Bearer ${TOKEN}`, [VAULT_RUNTIME_HEADER]: '1', ...headers };
}

function jsonRequest(socketPath: string, path: string, body: unknown): Promise<HttpResponse> {
  return request(socketPath, {
    method: 'POST',
    path,
    headers: authorized({ 'content-type': 'application/json' }),
    body: Buffer.from(JSON.stringify(body)),
  });
}

function errorCode(response: HttpResponse): string {
  return (JSON.parse(response.body.toString('utf8')) as { error: { code: string } }).error.code;
}

/**
 * Bind a socket in a child process and SIGKILL it: the kernel closes the
 * listener but never unlinks the path, which is exactly the stale state the
 * listener must clean up (and never confuse with a live one).
 */
async function createStaleSocket(path: string): Promise<void> {
  const script = `const net = require('node:net'); const server = net.createServer(); server.listen(${JSON.stringify(path)}, () => console.log('ready'));`;
  const child = spawn(process.execPath, ['-e', script], { stdio: ['ignore', 'pipe', 'ignore'] });
  await new Promise<void>((resolve, reject) => {
    child.stdout?.on('data', (chunk: Buffer) => {
      if (String(chunk).includes('ready')) resolve();
    });
    child.once('exit', (code) => reject(new Error(`stale socket helper exited before ready: ${String(code)}`)));
  });
  child.kill('SIGKILL');
  await new Promise<void>((resolve) => child.once('exit', () => resolve()));
}

async function checkConfiguredVaultListener(): Promise<void> {
  const root = mkdtempSync(join(tmpdir(), 'peri-vlt-cfg-'));
  const socketPath = join(root, 'v.sock');
  const settingsPath = join(root, 'settings.json');
  const previous = process.env.PERI_SANDBOX_SETTINGS;
  let vault: Awaited<ReturnType<typeof startSwarmVault>> | undefined;
  try {
    writeFileSync(
      settingsPath,
      JSON.stringify({
        sandboxesRoot: join(root, 'sandboxes'),
        periPath: process.execPath,
        periSha256: 'a'.repeat(64),
        defaultProfile: 'default',
        profiles: {
          default: {
            allowedDomains: ['ordinary.example.org', '*.example.com:443', 'upload.example.net:8443'],
            vaultCredentialHosts: ['api.example.com'],
            runtimeReadPaths: [],
            memoryMax: '1G',
            tasksMax: 32,
            cpuQuota: '100%',
          },
        },
      }),
    );
    process.env.PERI_SANDBOX_SETTINGS = settingsPath;
    const options = {
      root: join(root, 'sandboxes'),
      token: TOKEN,
      env: {
        PERI_SWARM_BUN_VAULT_SOCKET: socketPath,
        PERI_SANDBOX_PROVIDER: process.platform === 'linux' ? 'process-group' : 'auto',
      },
    };
    vault = await startSwarmVault(options);
    const runtime = vault.runtime;
    assert.ok(runtime);
    const otherSocket = join(root, 'other.sock');
    await assert.rejects(startSwarmVault({
      ...options, env: { ...options.env, PERI_SWARM_BUN_VAULT_SOCKET: otherSocket },
    }), (error: unknown) => error instanceof SwarmError && error.code === 'conflict');
    assert.equal(existsSync(otherSocket), false);

    const input = { ...PLAN, allowedDomains: ['api.example.com', 'upload.example.net'] };
    const expectedDomains = ['api.example.com:443', 'upload.example.net:8443'];
    assert.deepEqual(runtime.validate(input).allowedDomains, expectedDomains);
    const handshake = await request(socketPath, { path: '/internal/v1/vault-runtime', headers: authorized() });
    const reply = await jsonRequest(socketPath, `/internal/v1/vault-sandboxes/${ENV_ID}/validate`, input);
    if (process.platform === 'darwin') assert.equal(runtime.providerSupported, false);
    if (!runtime.providerSupported) {
      assert.equal(handshake.status, 503);
      assert.equal(errorCode(handshake), 'vault_provider_unsupported');
      assert.equal(reply.status, 503);
      assert.equal(errorCode(reply), 'vault_stop_unconfirmed');
    } else {
      assert.equal(handshake.status, 200);
      assert.equal(JSON.parse(handshake.body.toString('utf8')).bootConfirmed, true);
      assert.equal(reply.status, 200);
      const { plan } = JSON.parse(reply.body.toString('utf8')) as { plan: CompiledVaultPlan };
      assert.deepEqual(plan.allowedDomains, expectedDomains);
    }
    await vault.close();
    vault = undefined;
    assert.equal(existsSync(socketPath), false);
    vault = await startSwarmVault(options);
    assert.notEqual(vault.runtime?.bootId, runtime.bootId);
  } finally {
    if (previous === undefined) delete process.env.PERI_SANDBOX_SETTINGS;
    else process.env.PERI_SANDBOX_SETTINGS = previous;
    try {
      await vault?.close();
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  }
}

async function main(): Promise<void> {
  if (typeof Bun === 'undefined') throw new Error('uds.bun.js must run under Bun');
  await checkConfiguredVaultListener();
  const root = mkdtempSync(join(tmpdir(), 'peri-vault-uds-'));
  const socketPath = join(root, 'v.sock');
  assert.ok(Buffer.byteLength(socketPath) <= 100, `test socket path is too long: ${socketPath}`);
  const calls: boolean[] = [];
  const innerToken = crypto.randomUUID();
  let forwarded = 0;
  let now = Date.parse('2026-01-01T00:00:00Z');
  let upstream: ReturnType<typeof Bun.serve> | undefined;
  const runtime = new VaultRuntime({
    root,
    idleMs: 1,
    now: () => new Date(now),
    deployment: { allowedDomains: ['api.example.com'], credentialHosts: ['api.example.com'] },
    srt: {
      available: true,
      reason: 'ok',
      version: '0.0.81',
      fingerprint: 'a'.repeat(64),
    },
    provider: { kind: 'macos-process-group', supported: true, bootProof: () => true },
    startSandbox: async (options: StartSandboxOptions): Promise<SandboxInstance> => {
      calls.push(options.vault?.credentialEnv?.TOKEN_A === MARKER);
      if (upstream === undefined) throw new Error('workspace MCP fixture is not listening');
      const sandboxRoot = join(options.sandboxesRoot ?? '', options.sandboxId ?? '');
      return new FakeSandboxInstance({
        sandboxId: options.sandboxId ?? '',
        runId: 'run_uds_1',
        token: innerToken,
        workspacePath: join(sandboxRoot, 'workspace'),
        sandboxRoot,
        mcpUrl: new URL('/mcp', upstream.url).toString(),
      });
    },
    bootId: 'boot_uds_0123456789abcdef0123456789abcd',
  });
  let server: Awaited<ReturnType<typeof startVaultServer>> | undefined;
  try {
    upstream = Bun.serve({
      hostname: '127.0.0.1',
      port: 0,
      async fetch(request) {
        forwarded += 1;
        const url = new URL(request.url);
        const isolated =
          url.pathname === '/mcp' &&
          url.search === '' &&
          request.headers.get('authorization') === `Bearer ${innerToken}` &&
          !request.headers.has(VAULT_RUNTIME_HEADER) &&
          !request.headers.has('x-peri-vault-permit');
        if (!isolated) return new Response(null, { status: 403 });
        if (request.method === 'DELETE') return new Response(null, { status: 204 });
        if (request.headers.get('accept') === 'text/event-stream') {
          return new Response(
            new ReadableStream<Uint8Array>({
              start(controller) {
                controller.enqueue(new TextEncoder().encode('data: ready\n\n'));
              },
            }),
            { headers: { 'content-type': 'text/event-stream' } },
          );
        }
        if (
          request.method === 'POST' &&
          (request.headers.get('mcp-method') !== 'server/discover' || (await request.text()) !== '{}')
        )
          return new Response(null, { status: 422 });
        return new Response('workspace-result', {
          headers: { 'content-type': 'text/plain', 'x-private-fixture': 'not-forwarded' },
        });
      },
    });
    mkdirSync(root, { recursive: true, mode: 0o700 });
    server = await startVaultServer({ runtime, token: TOKEN, socketPath });
    const entry = lstatSync(socketPath);
    assert.equal(entry.isSocket(), true, 'vault path is not a Unix socket');
    assert.equal(entry.mode & 0o777, 0o600, 'vault socket is not 0600');
    assert.equal(lstatSync(dirname(socketPath)).mode & 0o777, 0o700, 'vault socket directory is not 0700');

    const anonymous = await request(socketPath, { path: '/internal/v1/vault-runtime' });
    assert.equal(anonymous.status, 401);
    const wrongToken = await request(socketPath, {
      path: '/internal/v1/vault-runtime',
      headers: { authorization: 'Bearer wrong', [VAULT_RUNTIME_HEADER]: '1' },
    });
    assert.equal(wrongToken.status, 401);
    const noRuntime = await request(socketPath, {
      path: '/internal/v1/vault-runtime',
      headers: { authorization: `Bearer ${TOKEN}` },
    });
    assert.equal(noRuntime.status, 409);
    assert.equal(errorCode(noRuntime), 'vault_runtime_mismatch');

    const handshake = await request(socketPath, {
      path: '/internal/v1/vault-runtime',
      headers: authorized(),
    });
    assert.equal(handshake.status, 200);
    const handshakeBody = JSON.parse(handshake.body.toString('utf8')) as Record<string, unknown>;
    assert.equal(handshakeBody.vault_runtime, 1);
    assert.equal(handshakeBody.bootId, runtime.bootId);
    assert.deepEqual(handshakeBody.srt, {
      available: true,
      reason: 'ok',
      version: '0.0.81',
      fingerprint: 'a'.repeat(64),
    });

    const plainEnv = await jsonRequest(socketPath, '/internal/v1/vault-sandboxes/env_plain/reserve', {
      generation: 1,
    });
    assert.equal(plainEnv.status, 400);
    assert.equal(errorCode(plainEnv), 'invalid_logical_env_id');

    const reserve = await jsonRequest(socketPath, `/internal/v1/vault-sandboxes/${ENV_ID}/reserve`, {
      ...RESERVATION,
      bootId: runtime.bootId,
      generation: 1,
    });
    assert.equal(reserve.status, 200);
    const lookup = await request(socketPath, {
      path: `/internal/v1/vault-sandboxes/status?operation=${RESERVATION.operationId}`,
      headers: authorized(),
    });
    assert.equal(lookup.status, 200);
    const reservation = JSON.parse(lookup.body.toString('utf8')) as {
      sandboxId: string;
      workspacePath: string;
      sessionId: string;
      rootId: string;
    };
    assert.equal(reservation.sessionId, RESERVATION.sessionId);
    assert.equal(reservation.rootId, RESERVATION.rootId);
    assert.equal(reservation.workspacePath === join(runtime.root, reservation.sandboxId, 'workspace'), true);
    const validate = await jsonRequest(socketPath, `/internal/v1/vault-sandboxes/${ENV_ID}/validate`, PLAN);
    assert.equal(validate.status, 200);
    const { plan } = JSON.parse(validate.body.toString('utf8')) as { plan: CompiledVaultPlan };
    const reconciled = await jsonRequest(socketPath, `/internal/v1/vault-sandboxes/${ENV_ID}/reconcile`, {
      ...RESERVATION,
      bootId: runtime.bootId,
      fenceEpoch: runtime.fenceEpoch,
      generation: 1,
      sandboxId: reservation.sandboxId,
      workspacePath: reservation.workspacePath,
      plan,
    });
    assert.equal(reconciled.status, 200);

    const prepare = await jsonRequest(socketPath, `/internal/v1/vault-sandboxes/${ENV_ID}/prepare`, {
      bootId: runtime.bootId,
      fenceEpoch: runtime.fenceEpoch,
      operationId: OPERATION,
      sandboxId: reservation.sandboxId,
      sessionId: 'sess_uds_1',
      rootId: 'root_uds_1',
      generation: 1,
      plan,
    });
    assert.equal(prepare.status, 200);
    const permit = JSON.parse(prepare.body.toString('utf8')) as { permitId: string; plan: CompiledVaultPlan };
    assert.deepEqual(permit.plan, plan);

    const frame = encodeVaultFrame(buildCredentialEnv(plan.credentials, { TOKEN_A: MARKER }));
    const start = await request(socketPath, {
      method: 'POST',
      path: `/internal/v1/vault-sandboxes/${ENV_ID}/start`,
      headers: authorized({
        'content-type': 'application/octet-stream',
        'x-peri-vault-permit': permit.permitId,
        'x-peri-vault-operation': OPERATION,
        'x-peri-vault-generation': '1',
      }),
      body: frame,
    });
    assert.equal(start.status, 200);
    const started = JSON.parse(start.body.toString('utf8')) as { state: string; runId: string };
    assert.equal(started.state, 'ready');
    assert.equal(start.body.toString('utf8').includes(MARKER), false, 'start response reflected a value');
    assert.equal(calls.length, 1);
    assert.equal(calls[0], true, 'SRT 未收到合成测试值');

    const status = await request(socketPath, {
      path: `/internal/v1/vault-sandboxes/${ENV_ID}/status?operation=${OPERATION}`,
      headers: authorized(),
    });
    assert.equal(status.status, 200);
    assert.equal((JSON.parse(status.body.toString('utf8')) as { state: string }).state, 'ready');
    assert.equal(status.body.toString('utf8').includes(MARKER), false);
    const byOperation = await request(socketPath, {
      path: `/internal/v1/vault-sandboxes/status?operation=${OPERATION}`,
      headers: authorized(),
    });
    assert.equal(byOperation.status, 200);
    assert.equal((JSON.parse(byOperation.body.toString('utf8')) as { runId: string }).runId, started.runId);

    const workspaces = `/internal/v1/vault-workspaces/${reservation.sandboxId}`;
    const mcp = `${workspaces}/1/${started.runId}/mcp`;
    for (const path of [`${workspaces}/2/${started.runId}/mcp`, `${workspaces}/1/run_other/mcp`]) {
      const denied = await request(socketPath, { path, headers: authorized() });
      assert.equal(denied.status, 409);
      assert.equal(errorCode(denied), 'vault_run_mismatch');
    }
    assert.equal((await request(socketPath, { path: mcp })).status, 401);
    assert.equal(forwarded, 0);
    for (const method of ['POST', 'GET', 'DELETE']) {
      const proxied = await request(socketPath, {
        method,
        path: `${mcp}?untrusted=query`,
        headers: authorized({ 'mcp-method': 'server/discover', 'x-peri-vault-permit': 'not-forwarded' }),
        ...(method === 'POST' ? { body: Buffer.from('{}') } : {}),
      });
      assert.equal(proxied.status, method === 'DELETE' ? 204 : 200);
      assert.equal(proxied.headers['cache-control'], 'no-store');
      assert.equal(proxied.headers['x-private-fixture'], undefined);
      if (method !== 'DELETE') assert.equal(proxied.body.toString('utf8').includes('workspace-result'), true);
    }
    assert.equal(forwarded, 3);

    const receipt = { bootId: runtime.bootId, generation: 1, runId: started.runId, inputId: 'receipt_uds' };
    const receiptPath = `/internal/v1/vault-sandboxes/${ENV_ID}`;
    const held = await jsonRequest(socketPath, `${receiptPath}/hold`, receipt);
    assert.equal(held.status, 200);
    assert.equal((JSON.parse(held.body.toString('utf8')) as { renewAfterMs: number }).renewAfterMs, 20_000);
    assert.equal((await jsonRequest(socketPath, `${receiptPath}/renew`, receipt)).status, 200);
    assert.equal((await jsonRequest(socketPath, `${receiptPath}/release`, receipt)).status, 204);
    const renewReleased = await jsonRequest(socketPath, `${receiptPath}/renew`, receipt);
    assert.equal(renewReleased.status, 409);
    assert.equal(errorCode(renewReleased), 'vault_hold_invalid');

    const deadline = AbortSignal.timeout(5_000);
    const events = await fetch(`http://localhost${mcp}`, {
      unix: socketPath,
      headers: authorized({ accept: 'text/event-stream' }),
      signal: deadline,
    });
    assert.equal(events.status, 200);
    assert.equal(events.headers.get('content-type'), 'text/event-stream');
    assert.ok(events.body);
    const stream = events.body.getReader();
    const first = await stream.read();
    assert.equal(new TextDecoder().decode(first.value).includes('data: ready'), true);
    now += 1;
    await runtime.sweepIdle();
    assert.equal(runtime.statusByOperation(OPERATION).state, 'ready');

    const fence = await jsonRequest(socketPath, `/internal/v1/vault-sandboxes/${ENV_ID}/fence`, {
      bootId: runtime.bootId,
      fenceEpoch: 0,
    });
    assert.equal(fence.status, 200);
    assert.equal((JSON.parse(fence.body.toString('utf8')) as { fenceEpoch: number }).fenceEpoch, 1);
    assert.equal((await stream.read()).done, true);
    assert.equal(deadline.aborted, false, 'fence 没有主动结束 SSE 流');
    const fencedMcp = await request(socketPath, { path: mcp, headers: authorized() });
    assert.equal(fencedMcp.status, 409);
    assert.equal(errorCode(fencedMcp), 'vault_run_mismatch');
    assert.equal(forwarded, 4);

    // A second listener on the live socket is refused, never silently replaced.
    const live = await startVaultServer({ runtime, token: TOKEN, socketPath }).then(
      () => null,
      (error: unknown) => error,
    );
    assert.ok(live instanceof SwarmError, 'a live socket must not be replaced');
    assert.equal(live.code, 'conflict');

    server.stop();
    server = undefined;
    assert.equal(existsSync(socketPath), false, 'stop must unlink its own socket');

    // A stale socket file is removed only after confirming no listener accepts.
    const stalePath = join(root, 'stale.sock');
    await createStaleSocket(stalePath);
    assert.equal(lstatSync(stalePath).isSocket(), true, 'expected a leftover stale socket file');
    server = await startVaultServer({ runtime, token: TOKEN, socketPath: stalePath });
    assert.equal(lstatSync(stalePath).isSocket(), true);
    server.stop();
    server = undefined;

    // A symlink or a live listener at the path is a hard refusal.
    const linkPath = join(root, 'link.sock');
    symlinkSync(join(root, 'elsewhere.sock'), linkPath);
    const linked = await startVaultServer({ runtime, token: TOKEN, socketPath: linkPath }).then(
      () => null,
      (error: unknown) => error,
    );
    assert.ok(linked instanceof SwarmError, 'a symlink must be refused');
    assert.equal(linked.code, 'conflict');

    // The directory must already be private; a loose directory is refused.
    const looseDir = join(root, 'loose');
    mkdirSync(looseDir, { mode: 0o755 });
    chmodSync(looseDir, 0o755);
    const loose = await startVaultServer({ runtime, token: TOKEN, socketPath: join(looseDir, 'v.sock') }).then(
      () => null,
      (error: unknown) => error,
    );
    assert.ok(loose instanceof SwarmError, 'a 0755 socket directory must be refused');
    assert.equal(loose.code, 'invalid_config');
    assert.equal(existsSync(join(looseDir, 'v.sock')), false);

    // The TCP surface never registers the vault control routes.
    const tcpRoot = mkdtempSync(join(tmpdir(), 'peri-vault-tcp-'));
    const fake = createFakeStarter();
    const manager = new SwarmManager({ root: tcpRoot, startSandbox: fake.start });
    const tcp = Bun.serve({
      hostname: '127.0.0.1',
      port: 0,
      fetch: createSwarmRequestHandler({ manager, token: TOKEN }),
    });
    try {
      const tcpEnsure = await fetch(new URL('/v1/sandboxes', tcp.url), {
        method: 'POST',
        headers: authorized({ 'content-type': 'application/json' }),
        body: JSON.stringify({ logicalEnvId: ENV_ID }),
      });
      assert.equal(tcpEnsure.status, 403);
      await tcpEnsure.body?.cancel();
      assert.equal(fake.calls.length, 0);
      for (const [method, path] of [
        ['GET', '/internal/v1/vault-runtime'],
        ['GET', `/internal/v1/vault-sandboxes/status?operation=${RESERVATION.operationId}`],
        ['POST', `${receiptPath}/hold`],
        ['GET', mcp],
        ['POST', mcp],
        ['DELETE', mcp],
      ] as const) {
        const reply = await fetch(new URL(path, tcp.url), { method, headers: authorized() });
        assert.equal(reply.status, 404);
        await reply.body?.cancel();
      }
      assert.equal(forwarded, 4);
    } finally {
      tcp.stop(true);
      await manager.closeAll();
      rmSync(tcpRoot, { recursive: true, force: true });
    }

    console.log(JSON.stringify({ event: 'vault_uds_checks_passed' }));
  } finally {
    server?.stop();
    upstream?.stop(true);
    await runtime.closeAll().catch(() => undefined);
    rmSync(root, { recursive: true, force: true });
  }
}

await main().catch((error: unknown) => {
  console.error(error instanceof Error ? error.message : String(error));
  process.exit(1);
});
