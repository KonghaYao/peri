import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import type { SandboxInstance, StartSandboxOptions } from '../../src/instance/types.js';
import { SwarmManager } from '../../src/swarm/manager.js';
import { createSwarmRequestHandler } from '../../src/swarm/server.js';
import {
  VAULT_RUNTIME_HEADER,
  createVaultRequestHandler,
  resolveVaultSocketPath,
  vaultSocketParentExists,
} from '../../src/swarm/vault-server.js';
import {
  MAX_VAULT_PLAN_JSON_BYTES,
  MAX_VAULT_FRAME_BYTES,
  MAX_VAULT_JSON_BYTES,
  buildCredentialEnv,
  encodeVaultFrame,
  type CompiledVaultPlan,
} from '../../src/vault/credentials.js';
import { VaultRuntime, type VaultRuntimeOptions } from '../../src/vault/runtime.js';
import type { SrtVaultStatus } from '../../src/vault/srt-patch.js';
import { FakeSandboxInstance, createFakeStarter } from '../swarm/harness.js';

const MARKER = crypto.randomUUID();
const TOKEN = crypto.randomUUID();
const ENV_ID = 'env_vlt_server_1';
const OPERATION = 'op_server_1';
const RESERVATION = { operationId: 'reserve_server_1', sessionId: 'sess_server_1', rootId: 'root_server_1' };
const PLAN = { credentials: [{ name: 'TOKEN_A', networking: 'limited', allowedHosts: ['api.example.com'] }] } as const;
const BASE = 'http://localhost';
const HEALTHY_SRT: SrtVaultStatus = {
  available: true,
  reason: 'ok',
  version: '0.0.81',
  fingerprint: 'a'.repeat(64),
};

interface HandlerHarness {
  root: string;
  runtime: VaultRuntime;
  handler: (request: Request) => Promise<Response>;
  calls: number;
}

type HandlerOverrides = { srt?: SrtVaultStatus; supported?: boolean; deployment?: VaultRuntimeOptions['deployment'] };

function harness(overrides: HandlerOverrides = {}): HandlerHarness {
  const root = mkdtempSync(join(tmpdir(), 'peri-vault-handler-'));
  let calls = 0;
  const runtime = new VaultRuntime({
    root,
    deployment: overrides.deployment ?? { allowedDomains: ['api.example.com'], credentialHosts: ['api.example.com'] },
    srt: overrides.srt ?? HEALTHY_SRT,
    provider: { kind: 'macos-process-group', supported: overrides.supported ?? true, bootProof: () => true },
    startSandbox: async (options: StartSandboxOptions): Promise<SandboxInstance> => {
      calls += 1;
      const sandboxRoot = join(options.sandboxesRoot ?? '', options.sandboxId ?? '');
      const instance = new FakeSandboxInstance({
        sandboxId: options.sandboxId ?? '',
        runId: 'run_http_1',
        token: crypto.randomUUID(),
        workspacePath: join(sandboxRoot, 'workspace'),
        sandboxRoot,
        mcpUrl: 'http://127.0.0.1:1/mcp',
      });
      return instance;
    },
    bootId: 'boot_server_0123456789abcdef0123456789ab',
  });
  return {
    root,
    runtime,
    handler: createVaultRequestHandler({ runtime, token: TOKEN }),
    get calls() {
      return calls;
    },
  };
}

async function withHarness(
  operation: (h: HandlerHarness) => Promise<void>,
  overrides: HandlerOverrides = {},
): Promise<void> {
  const h = harness(overrides);
  try {
    await operation(h);
  } finally {
    await h.runtime.closeAll().catch(() => undefined);
    rmSync(h.root, { recursive: true, force: true });
  }
}

function authorized(path: string, init: RequestInit = {}): Request {
  return new Request(`${BASE}${path}`, {
    ...init,
    headers: {
      authorization: `Bearer ${TOKEN}`,
      [VAULT_RUNTIME_HEADER]: '1',
      ...(init.headers as Record<string, string> | undefined),
    },
  });
}

function json(path: string, body: unknown, init: RequestInit = {}): Request {
  return authorized(path, {
    method: 'POST',
    ...init,
    headers: { 'content-type': 'application/json', ...(init.headers as Record<string, string> | undefined) },
    body: JSON.stringify(body),
  });
}

function prepareBody(h: HandlerHarness, sandboxId: string, plan: CompiledVaultPlan): Record<string, unknown> {
  return {
    bootId: h.runtime.bootId,
    fenceEpoch: h.runtime.fenceEpoch,
    operationId: OPERATION,
    sandboxId,
    sessionId: RESERVATION.sessionId,
    rootId: RESERVATION.rootId,
    generation: 1,
    plan,
  };
}

function reconcilePlan(
  h: HandlerHarness,
  reservation: { sandboxId: string; workspacePath: string },
  plan: CompiledVaultPlan,
  generation = 1,
): Promise<Response> {
  return h.handler(
    json(`/internal/v1/vault-sandboxes/${ENV_ID}/reconcile`, {
      ...prepareBody(h, reservation.sandboxId, plan),
      ...RESERVATION,
      workspacePath: reservation.workspacePath,
      generation,
    }),
  );
}

function startBody(values: Record<string, string> = { TOKEN_A: MARKER }): Buffer {
  return encodeVaultFrame(buildCredentialEnv([{ name: 'TOKEN_A', injectHosts: ['api.example.com'] }], values));
}

function startRequest(body: Uint8Array, headers: Record<string, string>): Request {
  return authorized(`/internal/v1/vault-sandboxes/${ENV_ID}/start`, {
    method: 'POST',
    headers: { 'content-type': 'application/octet-stream', ...headers },
    body: body as unknown as BodyInit,
  });
}

async function errorPayload(response: Response): Promise<{ error: { code: string; message: string } }> {
  return (await response.json()) as { error: { code: string; message: string } };
}

test('the handshake requires the bearer, vault_runtime=1 and a usable patch', async () => {
  await withHarness(async (h) => {
    const anonymous = await h.handler(new Request(`${BASE}/internal/v1/vault-runtime`));
    assert.equal(anonymous.status, 401);
    const wrong = await h.handler(
      new Request(`${BASE}/internal/v1/vault-runtime`, { headers: { authorization: 'Bearer wrong' } }),
    );
    assert.equal(wrong.status, 401);
    const noRuntime = await h.handler(
      new Request(`${BASE}/internal/v1/vault-runtime`, { headers: { authorization: `Bearer ${TOKEN}` } }),
    );
    assert.equal(noRuntime.status, 409);
    assert.equal((await errorPayload(noRuntime)).error.code, 'vault_runtime_mismatch');
    const ok = await h.handler(authorized('/internal/v1/vault-runtime', { headers: { [VAULT_RUNTIME_HEADER]: '1' } }));
    assert.equal(ok.status, 200);
    const body = (await ok.json()) as Record<string, unknown>;
    assert.equal(body.vault_runtime, 1);
    assert.equal(body.bootId, h.runtime.bootId);
    assert.equal(body.fenceEpoch, 0);
    assert.equal(body.providerSupported, true);
    assert.deepEqual(body.srt, HEALTHY_SRT);
    const headers = JSON.stringify([...ok.headers.entries()]);
    assert.equal(headers.includes(TOKEN), false);
  });
});

test('the handshake refuses an unusable patch or provider with fixed codes', async () => {
  await withHarness(
    async (h) => {
      const response = await h.handler(authorized('/internal/v1/vault-runtime'));
      assert.equal(response.status, 503);
      assert.equal((await errorPayload(response)).error.code, 'vault_patch_missing');
    },
    { srt: { available: false, reason: 'patch_missing', version: null, fingerprint: null } },
  );
  await withHarness(
    async (h) => {
      const response = await h.handler(authorized('/internal/v1/vault-runtime'));
      assert.equal(response.status, 503);
      assert.equal((await errorPayload(response)).error.code, 'vault_patch_mismatch');
    },
    { srt: { available: false, reason: 'patch_mismatch', version: null, fingerprint: null } },
  );
  await withHarness(
    async (h) => {
      const response = await h.handler(authorized('/internal/v1/vault-runtime'));
      assert.equal(response.status, 503);
      assert.equal((await errorPayload(response)).error.code, 'vault_provider_unsupported');
    },
    { supported: false },
  );
});

test('environment routes reject non-vault ids and non-POST verbs', async () => {
  await withHarness(async (h) => {
    const plain = await h.handler(json('/internal/v1/vault-sandboxes/env_plain/reserve', { generation: 1 }));
    assert.equal(plain.status, 400);
    assert.equal((await errorPayload(plain)).error.code, 'invalid_logical_env_id');
    const getReserve = await h.handler(authorized(`/internal/v1/vault-sandboxes/${ENV_ID}/reserve`));
    assert.equal(getReserve.status, 405);
    const deleteStatus = await h.handler(
      authorized(`/internal/v1/vault-sandboxes/${ENV_ID}/status`, { method: 'DELETE' }),
    );
    assert.equal(deleteStatus.status, 405);
    const unknown = await h.handler(authorized('/internal/v1/unknown'));
    assert.equal(unknown.status, 404);
  });
});

test('the full vault lifecycle is reachable only with the bearer and handshake', async () => {
  await withHarness(async (h) => {
    const validate = await h.handler(json(`/internal/v1/vault-sandboxes/${ENV_ID}/validate`, PLAN));
    assert.equal(validate.status, 200);
    const validated = (await validate.json()) as { plan: CompiledVaultPlan };
    assert.deepEqual(validated.plan.allowedDomains, ['api.example.com:443', 'api.example.com:8443']);

    const reserve = await h.handler(
      json(`/internal/v1/vault-sandboxes/${ENV_ID}/reserve`, { ...RESERVATION, bootId: h.runtime.bootId, generation: 1 }),
    );
    assert.equal(reserve.status, 200);
    const reservation = (await reserve.json()) as { sandboxId: string; workspacePath: string };
    assert.match(reservation.sandboxId, /^sbx_[a-f0-9]{32}$/);
    const reconciled = await reconcilePlan(h, reservation, validated.plan);
    assert.equal(reconciled.status, 200);

    const body = prepareBody(h, reservation.sandboxId, validated.plan);
    const wrongPort = await h.handler(json(`/internal/v1/vault-sandboxes/${ENV_ID}/prepare`, {
      ...body,
      plan: { ...validated.plan, allowedDomains: ['api.example.com:8443'] },
    }));
    assert.equal(wrongPort.status, 409);
    assert.equal((await errorPayload(wrongPort)).error.code, 'vault_operation_conflict');
    const mismatchedHost = await h.handler(json(`/internal/v1/vault-sandboxes/${ENV_ID}/prepare`, {
      ...body,
      plan: { ...validated.plan, hosts: [] },
    }));
    assert.equal(mismatchedHost.status, 422);
    assert.equal((await errorPayload(mismatchedHost)).error.code, 'vault_plan_invalid');

    const prepare = await h.handler(json(`/internal/v1/vault-sandboxes/${ENV_ID}/prepare`, body));
    assert.equal(prepare.status, 200);
    const permit = (await prepare.json()) as { permitId: string; expiresAt: number };
    assert.match(permit.permitId, /^permit_[a-f0-9]{32}$/);
    assert.equal(permit.expiresAt > Date.now(), true);

    const start = await h.handler(
      startRequest(startBody(), {
        'x-peri-vault-permit': permit.permitId,
        'x-peri-vault-operation': OPERATION,
        'x-peri-vault-generation': '1',
      }),
    );
    assert.equal(start.status, 200);
    const started = (await start.json()) as Record<string, unknown>;
    assert.equal(started.state, 'ready');
    assert.equal(JSON.stringify(started).includes(MARKER), false);
    assert.equal(h.calls, 1);

    const status = await h.handler(authorized(`/internal/v1/vault-sandboxes/${ENV_ID}/status?operation=${OPERATION}`));
    assert.equal(status.status, 200);
    assert.equal(((await status.json()) as { state: string }).state, 'ready');

    const fenced = await h.handler(
      json(`/internal/v1/vault-sandboxes/${ENV_ID}/fence`, {
        bootId: h.runtime.bootId,
        fenceEpoch: 0,
      }),
    );
    assert.equal(fenced.status, 200);
    const fenceBody = (await fenced.json()) as { fenceEpoch: number; closed: boolean };
    assert.equal(fenceBody.fenceEpoch, 1);
    assert.equal(fenceBody.closed, true);

    const closed = await h.handler(json(`/internal/v1/vault-sandboxes/${ENV_ID}/close`, {}));
    assert.equal(closed.status, 200);
    assert.equal(((await closed.json()) as { closed: boolean }).closed, false);
  });
});

test('the private surface rejects a stale generation and an oversized frame', async () => {
  await withHarness(async (h) => {
    const reserve = await h.handler(
      json(`/internal/v1/vault-sandboxes/${ENV_ID}/reserve`, { ...RESERVATION, bootId: h.runtime.bootId, generation: 1 }),
    );
    const reservation = (await reserve.json()) as { sandboxId: string; workspacePath: string };
    const plan = h.runtime.validate(PLAN);
    assert.equal((await reconcilePlan(h, reservation, plan)).status, 200);
    const prepare = await h.handler(
      json(`/internal/v1/vault-sandboxes/${ENV_ID}/prepare`, prepareBody(h, reservation.sandboxId, plan)),
    );
    const permit = (await prepare.json()) as { permitId: string };
    const replay = await h.handler(json(`/internal/v1/vault-sandboxes/${ENV_ID}/prepare`, prepareBody(h, reservation.sandboxId, plan)));
    assert.equal(replay.status, 200);
    const view = (await replay.json()) as Record<string, unknown>;
    assert.equal('permitId' in view, false);
    assert.equal(view.state, 'prepared');
    assert.equal(view.replayed, true);
    assert.equal((await reconcilePlan(h, reservation, plan, 2)).status, 200);
    const stale = await h.handler(
      startRequest(startBody(), {
        'x-peri-vault-permit': permit.permitId,
        'x-peri-vault-operation': OPERATION,
        'x-peri-vault-generation': '1',
      }),
    );
    assert.equal(stale.status, 409);
    assert.equal((await errorPayload(stale)).error.code, 'vault_permit_invalid');
    const oversized = await h.handler(
      startRequest(new Uint8Array(MAX_VAULT_FRAME_BYTES + 1), {
        'x-peri-vault-permit': permit.permitId,
        'x-peri-vault-operation': OPERATION,
        'x-peri-vault-generation': '2',
      }),
    );
    assert.equal(oversized.status, 413);
    const oversizedReserve = await h.handler(
      json(`/internal/v1/vault-sandboxes/${ENV_ID}/reserve`, { plan: 'x'.repeat(MAX_VAULT_JSON_BYTES) }),
    );
    assert.equal(oversizedReserve.status, 413);
    for (const verb of ['prepare', 'reconcile']) {
      const oversizedPlan = await h.handler(
        json(`/internal/v1/vault-sandboxes/${ENV_ID}/${verb}`, { plan: 'x'.repeat(MAX_VAULT_PLAN_JSON_BYTES) }),
      );
      assert.equal(oversizedPlan.status, 413);
    }
  });
});

test('同一份合法编译计划可越过普通控制请求的字节上限并签发许可', async () => {
  const hosts = Array.from({ length: 16 }, (_, index) =>
    [`api-${index}`, 'a'.repeat(60), 'b'.repeat(60), 'c'.repeat(60), 'd'.repeat(48), 'example.com'].join('.'),
  );
  await withHarness(async (h) => {
    const plan = h.runtime.validate({
      allowedDomains: hosts,
      credentials: Array.from({ length: 16 }, (_, index) => ({ name: `PROVIDER_${index}`, networking: 'unrestricted' })),
    });
    assert.ok(Buffer.byteLength(JSON.stringify(plan)) > MAX_VAULT_JSON_BYTES);
    const reserve = await h.handler(
      json(`/internal/v1/vault-sandboxes/${ENV_ID}/reserve`, { ...RESERVATION, bootId: h.runtime.bootId, generation: 1 }),
    );
    assert.equal(reserve.status, 200);
    const reservation = (await reserve.json()) as { sandboxId: string; workspacePath: string };
    assert.equal((await reconcilePlan(h, reservation, plan)).status, 200);
    const response = await h.handler(
      json(`/internal/v1/vault-sandboxes/${ENV_ID}/prepare`, prepareBody(h, reservation.sandboxId, plan)),
    );
    assert.equal(response.status, 200);
    assert.deepEqual(((await response.json()) as { plan: CompiledVaultPlan }).plan, plan);
  }, { deployment: { allowedDomains: hosts, credentialHosts: hosts } });
});

test('start requires the octet-stream content type and the permit headers', async () => {
  await withHarness(async (h) => {
    const wrongType = await h.handler(
      authorized(`/internal/v1/vault-sandboxes/${ENV_ID}/start`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: '{}',
      }),
    );
    assert.equal(wrongType.status, 415);
    const missingHeaders = await h.handler(
      authorized(`/internal/v1/vault-sandboxes/${ENV_ID}/start`, {
        method: 'POST',
        headers: { 'content-type': 'application/octet-stream' },
        body: startBody() as unknown as BodyInit,
      }),
    );
    assert.equal(missingHeaders.status, 422);
    const body = await errorPayload(missingHeaders);
    assert.equal(body.error.code, 'vault_plan_invalid');
    assert.equal(body.error.message.includes(MARKER), false);
  });
});

test('the TCP swarm surface never exposes vault routes or env_vlt_ runs', async () => {
  const root = mkdtempSync(join(tmpdir(), 'peri-swarm-vault-refusal-'));
  const fake = createFakeStarter();
  const manager = new SwarmManager({ root, startSandbox: fake.start });
  const handler = createSwarmRequestHandler({ manager, token: TOKEN });
  try {
    const ensure = await handler(
      new Request('http://127.0.0.1:8081/v1/sandboxes', {
        method: 'POST',
        headers: { authorization: `Bearer ${TOKEN}`, 'content-type': 'application/json' },
        body: JSON.stringify({ logicalEnvId: ENV_ID }),
      }),
    );
    assert.equal(ensure.status, 403);
    assert.equal((await errorPayload(ensure)).error.code, 'vault_route_unavailable');
    const get = await handler(
      new Request(`http://127.0.0.1:8081/v1/sandboxes/${ENV_ID}`, {
        headers: { authorization: `Bearer ${TOKEN}` },
      }),
    );
    assert.equal(get.status, 403);
    const proxy = await handler(
      new Request(`http://127.0.0.1:8081/sandboxes/${ENV_ID}/mcp`, {
        method: 'POST',
        headers: { authorization: `Bearer ${TOKEN}` },
        body: '{}',
      }),
    );
    assert.equal(proxy.status, 403);
    const vaultRoute = await handler(new Request('http://127.0.0.1:8081/internal/v1/vault-runtime'));
    assert.equal(vaultRoute.status, 404);
    assert.equal(fake.calls.length, 0);
  } finally {
    await manager.closeAll();
    rmSync(root, { recursive: true, force: true });
  }
});

test('socket path resolution is absolute and the default is not auto-created by resolution', () => {
  assert.equal(resolveVaultSocketPath(undefined), '/run/peri-vault/v.sock');
  assert.equal(resolveVaultSocketPath('/tmp/peri-vault.sock'), '/tmp/peri-vault.sock');
  for (const value of ['relative.sock', '/tmp/../tmp/v.sock', '/tmp/a b.sock', `/tmp/${'a'.repeat(120)}.sock`])
    assert.throws(() => resolveVaultSocketPath(value));
  const root = mkdtempSync(join(tmpdir(), 'peri-vault-parent-'));
  try {
    assert.equal(vaultSocketParentExists(join(root, 'missing', 'v.sock')), false);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
