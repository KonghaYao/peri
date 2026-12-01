import assert from 'node:assert/strict';
import { mkdirSync, readdirSync, readFileSync, statSync, unlinkSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import test from 'node:test';
import { deriveSandboxId } from '../../src/instance/options.js';
import { SandboxError } from '../../src/instance/types.js';
import { buildCredentialEnv, encodeVaultFrame, type CompiledVaultPlan } from '../../src/vault/credentials.js';
import { VaultRuntime, VaultRuntimeError, type VaultPrepareInput } from '../../src/vault/runtime.js';
import { FakeSandboxInstance } from '../swarm/harness.js';
import { MARKER, PROFILE, type Harness, withHarness } from './runtime-harness.js';
const ENV_ID = 'env_vlt_test_1';
const OPERATION = 'op_test_1';
const RESERVATION = 'reserve_test_1';
const SESSION = 'sess_test_1';
const ROOT = 'root_test_1';
const PLAN = {
  credentials: [{ name: 'TOKEN_A', networking: 'limited' as const, allowedHosts: ['api.example.com'] }],
} as const;
const COMPILED_PLAN: CompiledVaultPlan = {
  hosts: ['api.example.com'],
  allowedDomains: ['api.example.com:443', 'api.example.com:8443'],
  credentials: [{ name: 'TOKEN_A', injectHosts: ['api.example.com'] }],
};
function errorOf(operation: () => unknown): VaultRuntimeError {
  try {
    operation();
  } catch (error) {
    assert.ok(error instanceof VaultRuntimeError, 'expected VaultRuntimeError');
    return error;
  }
  assert.fail('expected the operation to fail');
}

async function rejectionOf(operation: Promise<unknown>): Promise<VaultRuntimeError> {
  try {
    await operation;
  } catch (error) {
    assert.ok(error instanceof VaultRuntimeError, 'expected VaultRuntimeError');
    return error;
  }
  assert.fail('expected the promise to reject');
}

function bindPlan(
  runtime: VaultRuntime,
  reservation: ReturnType<VaultRuntime['reserve']>,
  plan: CompiledVaultPlan,
  generation = reservation.generation,
) {
  const { operationId, sessionId, rootId, logicalEnvId, sandboxId, workspacePath } = reservation;
  return runtime.reconcile({
    operationId,
    sessionId,
    rootId,
    logicalEnvId,
    sandboxId,
    workspacePath,
    bootId: runtime.bootId,
    fenceEpoch: runtime.fenceEpoch,
    generation,
    plan,
  });
}

function reserve(runtime: VaultRuntime, generation = 1) {
  const reservation = runtime.reserve({
    logicalEnvId: ENV_ID,
    bootId: runtime.bootId,
    generation,
    operationId: RESERVATION,
    sessionId: SESSION,
    rootId: ROOT,
  });
  return bindPlan(runtime, reservation, COMPILED_PLAN);
}

function prepare(runtime: VaultRuntime, generation = 1, operationId = OPERATION): VaultPrepareInput {
  return {
    logicalEnvId: ENV_ID,
    bootId: runtime.bootId,
    fenceEpoch: runtime.fenceEpoch,
    operationId,
    sandboxId: deriveSandboxId(ENV_ID),
    sessionId: 'sess_test_1',
    rootId: 'root_test_1',
    generation,
    plan: COMPILED_PLAN,
  };
}

function issuePermit(runtime: VaultRuntime, input: VaultPrepareInput) {
  const result = runtime.prepare(input);
  assert.ok('permitId' in result, '首次 prepare 未签发许可');
  return result;
}

function frameFor(values: Record<string, string> = { TOKEN_A: MARKER }): Buffer {
  const compiled = buildCredentialEnv([{ name: 'TOKEN_A', injectHosts: ['api.example.com'] }], values);
  return encodeVaultFrame(compiled);
}

async function startReserved(
  h: Harness,
  options: { generation?: number; operationId?: string; values?: Record<string, string>; frame?: Buffer } = {},
) {
  const generation = options.generation ?? 1;
  reserve(h.runtime, generation);
  const permit = issuePermit(h.runtime, prepare(h.runtime, generation, options.operationId));
  const frame = options.frame ?? frameFor(options.values);
  return await h.runtime.start({
    logicalEnvId: ENV_ID,
    permitId: permit.permitId,
    operationId: options.operationId ?? OPERATION,
    generation,
    frame,
  });
}

test('reserve/prepare/start/status/close runs the dedicated environment', async () => {
  await withHarness(async (h) => {
    const compiled = h.runtime.validate(PLAN);
    assert.deepEqual(compiled.allowedDomains, ['api.example.com:443', 'api.example.com:8443']);
    const reservation = reserve(h.runtime);
    assert.equal(reservation.state, 'reserved');
    assert.match(reservation.sandboxId, /^sbx_[a-f0-9]{32}$/);
    const permit = issuePermit(h.runtime, prepare(h.runtime));
    assert.match(permit.permitId, /^permit_[a-f0-9]{32}$/);

    const started = await h.runtime.start({
      logicalEnvId: ENV_ID,
      permitId: permit.permitId,
      operationId: OPERATION,
      generation: 1,
      frame: frameFor(),
    });
    assert.equal(started.state, 'ready');
    assert.equal(started.logicalEnvId, ENV_ID);
    assert.deepEqual(h.runtime.status(ENV_ID, OPERATION).state, 'ready');
    assert.equal(h.calls.length, 1);
    assert.deepEqual(h.calls[0]?.vault?.credentials, [{ name: 'TOKEN_A', injectHosts: ['api.example.com'] }]);
    assert.equal(h.valueHandedOff[0], true, 'SRT 未收到合成测试值');

    const closed = await h.runtime.close({ logicalEnvId: ENV_ID });
    assert.equal(closed.closed, true);
    assert.equal(h.runtime.status(ENV_ID).state, 'closed');
    assert.equal(h.instances[0]?.closedWith.length, 1);
    assert.equal(h.instances[0]?.closedWith[0]?.deleteData, false);
  });
});

test('清空挂载后的下一代使用显式拒绝出网的计划启动和关闭', async () => {
  await withHarness(async (h) => {
    await startReserved(h);
    const reservation = reserve(h.runtime);
    const fenced = await h.runtime.fence({ logicalEnvId: ENV_ID, bootId: h.runtime.bootId, fenceEpoch: 0 });
    assert.equal(fenced.closed, true);

    const plan = h.runtime.validate({ credentials: [] });
    const reconciled = bindPlan(h.runtime, reservation, plan, 2);
    assert.equal(reconciled.sandboxId, reservation.sandboxId);
    assert.equal(reconciled.workspacePath, reservation.workspacePath);
    const operationId = 'op_empty_generation';
    const input = prepare(h.runtime, 2, operationId);
    assert.equal(errorOf(() => h.runtime.prepare(input)).code, 'vault_operation_conflict');
    const permit = issuePermit(h.runtime, { ...input, plan });
    assert.deepEqual(permit.plan, { hosts: [], allowedDomains: [], credentials: [] });
    const started = await h.runtime.start({
      logicalEnvId: ENV_ID,
      permitId: permit.permitId,
      operationId,
      generation: 2,
      frame: encodeVaultFrame({}),
    });
    assert.equal(started.state, 'ready');
    assert.deepEqual(h.calls[1]?.vault, { credentials: [], allowedDomains: [] });
    const closed = await h.runtime.close({ logicalEnvId: ENV_ID, generation: 2 });
    assert.equal(closed.closed, true);
    assert.equal(h.runtime.statusByOperation(operationId).state, 'closed');
    assert.equal(h.instances[1]?.closedWith[0]?.deleteData, false);
  });
});

test('prepare 和 start 原样使用提交的快照端口，不添加部署新允许的端口', async () => {
  await withHarness(async (h) => {
    const input = prepare(h.runtime);
    const reservation = h.runtime.reserve({ ...input, operationId: RESERVATION });
    const submitted = { ...COMPILED_PLAN, allowedDomains: ['api.example.com:443'] };
    bindPlan(h.runtime, reservation, submitted);
    assert.deepEqual(h.runtime.validate(PLAN).allowedDomains, ['api.example.com:443', 'api.example.com:8443']);
    const permit = issuePermit(h.runtime, { ...input, plan: submitted });
    assert.deepEqual(permit.plan, submitted);
    submitted.allowedDomains.push('api.example.com:8443');

    const started = await h.runtime.start({
      logicalEnvId: ENV_ID,
      permitId: permit.permitId,
      operationId: OPERATION,
      generation: 1,
      frame: frameFor(),
    });
    assert.equal(started.state, 'ready');
    assert.deepEqual(h.calls[0]?.vault?.allowedDomains, ['api.example.com:443']);
  });
});

test('prepare 拒绝与预留绑定不符的主机、端口或凭据，即使重放同一操作', async () => {
  await withHarness(async (h) => {
    const input = prepare(h.runtime);
    const reservation = h.runtime.reserve({ ...input, operationId: RESERVATION });
    assert.equal(errorOf(() => h.runtime.prepare(input)).code, 'vault_operation_conflict');
    bindPlan(h.runtime, reservation, COMPILED_PLAN);
    issuePermit(h.runtime, input);
    const wrongHosts = {
      ...COMPILED_PLAN,
      hosts: ['api.example.com', 'uploads.example.org'],
      allowedDomains: [...COMPILED_PLAN.allowedDomains, 'uploads.example.org:443'],
    };
    for (const plan of [
      wrongHosts,
      { ...COMPILED_PLAN, allowedDomains: ['api.example.com:8443'] },
      { ...COMPILED_PLAN, credentials: [{ name: 'TOKEN_B', injectHosts: ['api.example.com'] }] },
    ]) {
      assert.equal(errorOf(() => h.runtime.prepare({ ...input, plan })).code, 'vault_operation_conflict');
    }
    assert.equal(errorOf(() => bindPlan(h.runtime, reservation, wrongHosts)).code, 'vault_operation_conflict');
    assert.equal(
      errorOf(() => bindPlan(h.runtime, { ...reservation, rootId: 'other_root' }, COMPILED_PLAN)).code,
      'vault_operation_conflict',
    );
    const replay = h.runtime.prepare(input);
    assert.equal('permitId' in replay, false, '重放不得返回许可');
    assert.deepEqual(replay, { ...h.runtime.status(ENV_ID, OPERATION), replayed: true });
    assert.equal(replay.state, 'prepared');
    assert.equal(h.calls.length, 0);
  });
});

test('a replayed start returns the recorded operation and never re-sends values', async () => {
  await withHarness(async (h) => {
    const first = await startReserved(h);
    assert.equal(first.state, 'ready');
    const reservation = h.runtime.status(ENV_ID);
    assert.equal(reservation.state, 'ready');
    const replay = await h.runtime.start({
      logicalEnvId: ENV_ID,
      permitId: 'permit_stale',
      operationId: OPERATION,
      generation: 1,
      frame: Buffer.from('not a frame'),
    });
    assert.equal(replay.state, 'ready');
    assert.equal(replay.replayed, true);
    assert.equal(h.calls.length, 1);
  });
});

test('the start frame is wiped after the hand-off', async () => {
  await withHarness(async (h) => {
    reserve(h.runtime);
    const permit = issuePermit(h.runtime, prepare(h.runtime));
    const frame = frameFor();
    assert.ok(frame.includes(Buffer.from(MARKER, 'ascii')));
    await h.runtime.start({
      logicalEnvId: ENV_ID,
      permitId: permit.permitId,
      operationId: OPERATION,
      generation: 1,
      frame,
    });
    assert.equal(
      frame.every((byte) => byte === 0),
      true,
      'frame bytes survived the start',
    );
  });
});

test('a declared credential without a value fails closed before the provider starts', async () => {
  await withHarness(async (h) => {
    const error = await rejectionOf(startReserved(h, { frame: encodeVaultFrame({ TOKEN_B: MARKER }) }));
    assert.equal(error.status, 422);
    assert.equal(error.code, 'credential_unavailable');
    assert.equal(error.message.includes(MARKER), false);
    assert.equal(h.calls.length, 0);
    const status = h.runtime.status(ENV_ID, OPERATION) as { state: string };
    assert.equal(status.state, 'failed');
  });
});

test('a value for an undeclared credential is refused without echoing it', async () => {
  await withHarness(async (h) => {
    const frame = encodeVaultFrame({ TOKEN_A: MARKER, TOKEN_UNDECLARED: 'other' });
    const error = await rejectionOf(startReserved(h, { frame }));
    assert.equal(error.code, 'vault_plan_invalid');
    assert.equal(error.message.includes(MARKER), false);
    assert.equal(h.calls.length, 0);
  });
});

test('a permit from another boot, epoch or generation is refused', async () => {
  await withHarness(async (h) => {
    reserve(h.runtime);
    const permit = issuePermit(h.runtime, prepare(h.runtime));
    const wrongBoot = errorOf(() =>
      h.runtime.prepare({ ...prepare(h.runtime), bootId: 'boot_other', operationId: 'op_boot' }),
    );
    assert.equal(wrongBoot.code, 'vault_boot_mismatch');
    assert.equal(
      errorOf(() => h.runtime.prepare({ ...prepare(h.runtime), fenceEpoch: 9, operationId: 'op_epoch' })).code,
      'vault_fence_stale',
    );
    const wrongGeneration = await rejectionOf(
      h.runtime.start({
        logicalEnvId: ENV_ID,
        permitId: permit.permitId,
        operationId: OPERATION,
        generation: 2,
        frame: frameFor(),
      }),
    );
    assert.equal(wrongGeneration.code, 'vault_generation_stale');
    assert.equal(h.calls.length, 0);
    const wrongPermit = await rejectionOf(
      h.runtime.start({
        logicalEnvId: ENV_ID,
        permitId: 'permit_wrong',
        operationId: OPERATION,
        generation: 1,
        frame: frameFor(),
      }),
    );
    assert.equal(wrongPermit.code, 'vault_permit_invalid');
  });
});

test('a newer generation revokes the older permit', async () => {
  await withHarness(async (h) => {
    const reservation = reserve(h.runtime, 1);
    const old = issuePermit(h.runtime, prepare(h.runtime, 1));
    assert.equal(errorOf(() => h.runtime.reserve({ ...reservation, generation: 2 })).code, 'vault_generation_stale');
    assert.equal(h.runtime.status(ENV_ID).generation, 1);
    assert.equal(h.runtime.status(ENV_ID, OPERATION).state, 'prepared');
    bindPlan(h.runtime, reservation, COMPILED_PLAN, 2);
    const error = await rejectionOf(
      h.runtime.start({
        logicalEnvId: ENV_ID,
        permitId: old.permitId,
        operationId: OPERATION,
        generation: 1,
        frame: frameFor(),
      }),
    );
    assert.equal(error.code, 'vault_permit_invalid');
    assert.equal(h.calls.length, 0);
  });
});

test('a permit expires after the 30-second TTL and is never reused', async () => {
  await withHarness(async (h) => {
    reserve(h.runtime);
    const permit = issuePermit(h.runtime, prepare(h.runtime));
    h.values.now += 30_001;
    const error = await rejectionOf(
      h.runtime.start({
        logicalEnvId: ENV_ID,
        permitId: permit.permitId,
        operationId: OPERATION,
        generation: 1,
        frame: frameFor(),
      }),
    );
    assert.equal(error.status, 410);
    assert.equal(error.code, 'vault_permit_expired');
    assert.equal(h.calls.length, 0);
    assert.equal((h.runtime.status(ENV_ID, OPERATION) as { state: string }).state, 'expired');
  });
});

test('fence revokes permits, closes the run and advances the epoch', async () => {
  await withHarness(async (h) => {
    await startReserved(h);
    assert.equal(h.runtime.fenceEpoch, 0);
    const fenced = await h.runtime.fence({ logicalEnvId: ENV_ID, bootId: h.runtime.bootId, fenceEpoch: 0 });
    assert.equal(fenced.closed, true);
    assert.equal(fenced.fenceEpoch, 1);
    assert.equal(h.runtime.fenceEpoch, 1);
    assert.equal(h.instances[0]?.closedWith.length, 1);
    assert.equal(h.instances[0]?.closedWith[0]?.deleteData, false);
    assert.equal(
      errorOf(() => h.runtime.prepare({ ...prepare(h.runtime), fenceEpoch: 0, operationId: 'op_old' })).code,
      'vault_fence_stale',
    );
    const staleFence = await rejectionOf(
      h.runtime.fence({ logicalEnvId: ENV_ID, bootId: h.runtime.bootId, fenceEpoch: 0 }),
    );
    assert.equal(staleFence.code, 'vault_fence_stale');
  });
});

test('reconcile accepts only the current boot epoch and generation', async () => {
  await withHarness(async (h) => {
    const reserved = reserve(h.runtime, 1);
    const reconciled = h.runtime.reconcile({
      logicalEnvId: ENV_ID,
      bootId: h.runtime.bootId,
      fenceEpoch: h.runtime.fenceEpoch,
      generation: 2,
    });
    assert.equal(reconciled.generation, 2);
    assert.equal(reserved.sandboxId, reconciled.sandboxId);
    assert.equal(
      errorOf(() =>
        h.runtime.reconcile({
          logicalEnvId: ENV_ID,
          bootId: 'boot_other',
          fenceEpoch: 0,
          generation: 2,
        }),
      ).code,
      'vault_boot_mismatch',
    );
    assert.equal(
      errorOf(() =>
        h.runtime.reconcile({ logicalEnvId: ENV_ID, bootId: h.runtime.bootId, fenceEpoch: 0, generation: 1 }),
      ).code,
      'vault_generation_stale',
    );
    assert.equal(
      errorOf(() =>
        h.runtime.reconcile({
          logicalEnvId: ENV_ID,
          bootId: h.runtime.bootId,
          fenceEpoch: 0,
          generation: 2,
          runId: 'run_missing',
        }),
      ).code,
      'vault_run_mismatch',
    );
  });
});

test('a missing reviewed SRT patch or an unsupported provider refuses the start', async () => {
  const unavailable = {
    srt: { available: false, reason: 'patch_missing' as const, version: null, fingerprint: null },
  };
  await withHarness(async (h) => {
    const error = await rejectionOf(startReserved(h));
    assert.equal(error.status, 503);
    assert.equal(error.code, 'vault_patch_missing');
    assert.equal(h.calls.length, 0);
  }, unavailable);
  await withHarness(
    async (h) => {
      const error = await rejectionOf(startReserved(h));
      assert.equal(error.status, 503);
      assert.equal(error.code, 'vault_provider_unsupported');
      assert.equal(h.calls.length, 0);
    },
    { provider: { kind: 'systemd-user-unit', supported: false } },
  );
});

test('no credential value reaches the sandbox root, policy or metadata', async () => {
  await withHarness(async (h) => {
    await startReserved(h);
    const seen: string[] = [];
    const visit = (path: string): void => {
      const entry = statSync(path);
      if (entry.isDirectory()) {
        for (const name of readdirSync(path)) visit(join(path, name));
      } else {
        seen.push(readFileSync(path, 'utf8'));
      }
    };
    visit(h.root);
    assert.ok(seen.length > 0, 'expected the fake start to write policy files');
    for (const content of seen) assert.equal(content.includes(MARKER), false, 'credential value reached disk');
    assert.equal(JSON.stringify(h.calls[0]?.vault?.credentials).includes(MARKER), false);
    assert.equal(JSON.stringify(h.calls[0]?.vault?.allowedDomains).includes(MARKER), false);
  });
});

test('按预留 operationId 对账，并拒绝其他 session 或 root 申请许可', async () => {
  await withHarness(async (h) => {
    const reserved = reserve(h.runtime);
    assert.deepEqual(h.runtime.statusByOperation(RESERVATION), reserved);
    assert.equal(reserved.operationId, RESERVATION);
    assert.equal(reserved.sessionId, SESSION);
    assert.equal(reserved.rootId, ROOT);
    assert.equal(reserved.workspacePath, join(h.runtime.root, reserved.sandboxId, 'workspace'));
    assert.equal(h.calls.length, 0);
    assert.equal(errorOf(() => h.runtime.statusByOperation('unknown_operation')).status, 404);
    for (const changes of [{ sessionId: 'other_session' }, { rootId: 'other_root' }]) {
      assert.equal(
        errorOf(() => h.runtime.prepare({ ...prepare(h.runtime), ...changes })).code,
        'vault_operation_conflict',
      );
    }
    assert.equal(
      errorOf(() => h.runtime.reserve({ ...reserved, logicalEnvId: 'env_vlt_other' })).code,
      'vault_operation_conflict',
    );
    assert.equal(errorOf(() => h.runtime.prepare(prepare(h.runtime, 1, RESERVATION))).code, 'vault_operation_conflict');
    const started = await startReserved(h);
    assert.deepEqual(h.runtime.statusByOperation(OPERATION), started);
    assert.equal(h.runtime.statusByOperation(RESERVATION).runId, started.runId);
  });
});

test('新 boot 保留预留、拒绝旧 boot 许可，并保留 operationId 的定向关闭边界', async () => {
  await withHarness(async (h) => {
    const reserved = reserve(h.runtime);
    const oldPermit = issuePermit(h.runtime, prepare(h.runtime));
    const restarted = new VaultRuntime({
      root: h.root,
      deployment: { allowedDomains: PROFILE.allowedDomains, credentialHosts: PROFILE.vaultCredentialHosts ?? [] },
      srt: h.runtime.srtStatus,
      provider: { kind: h.runtime.providerKind, supported: true, bootProof: () => true },
    });
    assert.notEqual(restarted.bootId, h.runtime.bootId);
    assert.deepEqual(restarted.statusByOperation(RESERVATION), { ...reserved, bootId: restarted.bootId });
    assert.equal(errorOf(() => restarted.prepare(prepare(h.runtime))).code, 'vault_boot_mismatch');
    assert.equal(errorOf(() => restarted.prepare(prepare(restarted))).code, 'vault_operation_conflict');
    bindPlan(restarted, reserved, COMPILED_PLAN);
    const newPermit = issuePermit(restarted, prepare(restarted, 1, 'op_restarted'));
    assert.deepEqual(newPermit.plan, COMPILED_PLAN);
    const frame = frameFor();
    const denied = await rejectionOf(
      restarted.start({
        logicalEnvId: ENV_ID,
        operationId: OPERATION,
        permitId: oldPermit.permitId,
        generation: 1,
        frame,
      }),
    );
    assert.equal(denied.code, 'vault_permit_invalid');
    assert.equal(
      frame.every((byte) => byte === 0),
      true,
    );

    const identity = { ...reserved, bootId: restarted.bootId };
    assert.equal(
      (await rejectionOf(restarted.close({ ...identity, workspacePath: '/wrong/workspace' }))).code,
      'vault_operation_conflict',
    );
    assert.equal((await restarted.close(identity)).closed, false);
    assert.equal((restarted.statusByOperation(RESERVATION) as typeof reserved).reservationState, 'closed');
    const replacementInput = { ...identity, logicalEnvId: 'env_vlt_replacement' };
    assert.equal(errorOf(() => restarted.reserve(replacementInput)).code, 'vault_operation_conflict');
    const replacement = restarted.reserve({ ...replacementInput, operationId: 'reserve_replacement' });
    assert.equal(restarted.statusByOperation(RESERVATION).logicalEnvId, ENV_ID);
    assert.equal(restarted.statusBySession(reserved.sessionId).logicalEnvId, replacement.logicalEnvId);
    await restarted.close(identity);
    assert.equal((restarted.statusByOperation(RESERVATION) as typeof reserved).reservationState, 'closed');
    assert.equal(restarted.statusBySession(reserved.sessionId).reservationState, 'live');
    assert.equal(restarted.statusBySession(reserved.sessionId).operationId, replacement.operationId);
    assert.equal(errorOf(() => restarted.prepare(prepare(restarted))).code, 'vault_operation_conflict');
  });
});

test('满表不淘汰已用 ID，只有全部停止后的显式 reconcile 才清表', async () => {
  await withHarness(async ({ runtime, calls }) => {
    const plan = runtime.validate({ credentials: [] });
    const reserved = runtime.reserve({ ...prepare(runtime), operationId: RESERVATION });
    bindPlan(runtime, reserved, plan);
    const first = { ...prepare(runtime), plan };
    const firstStart = { ...first, permitId: issuePermit(runtime, first).permitId };
    assert.equal((await runtime.start({ ...firstStart, frame: encodeVaultFrame({}) })).state, 'ready');
    const bootId = runtime.bootId;
    assert.equal(errorOf(() => runtime.reconcileBoot(bootId, 0)).code, 'vault_operation_conflict');
    await runtime.fence({ bootId, fenceEpoch: 0, logicalEnvId: ENV_ID });
    for (let index = 0; index < 510; index += 1)
      issuePermit(runtime, { ...prepare(runtime, 1, `op_fill_${index}`), plan });

    const fresh = { ...prepare(runtime, 1, 'op_overflow'), plan };
    const reserveNew = {
      bootId,
      generation: 1,
      rootId: ROOT,
      logicalEnvId: 'env_vlt_full',
      sessionId: 'sess_full',
      operationId: 'reserve_full',
    };
    const refusedFrame = encodeVaultFrame({});
    const errors = [
      errorOf(() => runtime.reserve(reserveNew)),
      errorOf(() => runtime.prepare(fresh)),
      await rejectionOf(runtime.start({ ...firstStart, operationId: fresh.operationId, frame: refusedFrame })),
    ];
    for (const { status, code } of errors)
      assert.deepEqual({ status, code }, { status: 503, code: 'vault_operation_registry_full' });
    assert.ok(refusedFrame.every((byte) => byte === 0));
    assert.equal(runtime.reserve(reserved).operationId, RESERVATION);
    assert.equal(runtime.statusByOperation(OPERATION).state, 'closed');
    const replay = runtime.prepare(first);
    assert.ok(!('permitId' in replay) && replay.replayed && replay.state === 'closed');
    assert.equal((await runtime.start({ ...firstStart, frame: encodeVaultFrame({}) })).replayed, true);
    assert.equal(calls.length, 1);
    assert.equal(errorOf(() => runtime.reconcileBoot(bootId, 1)).code, 'vault_stop_unconfirmed');
    assert.equal(runtime.bootId, bootId);

    await runtime.fence({ bootId, fenceEpoch: 1, logicalEnvId: ENV_ID });
    const next = runtime.reconcileBoot(bootId, 2);
    assert.notEqual(next.bootId, bootId);
    assert.equal(next.fenceEpoch, 0);
    assert.equal(runtime.statusBySession(SESSION).generation, 1);
    assert.equal(errorOf(() => runtime.statusByOperation(OPERATION)).code, 'vault_operation_unknown');
    assert.equal(errorOf(() => runtime.reserve(reserveNew)).code, 'vault_boot_mismatch');
    assert.equal(runtime.reserve({ ...reserveNew, bootId: next.bootId }).state, 'reserved');
  });
});

test('重启后的 Bun 不把旧 boot 遗留且仍存活的 workspace 锁当作关停证据', async () => {
  await withHarness(async (h) => {
    const reserved = reserve(h.runtime);
    const sandboxRoot = join(h.root, reserved.sandboxId);
    mkdirSync(sandboxRoot, { mode: 0o700 });
    const lock = join(sandboxRoot, '.lock');
    writeFileSync(lock, JSON.stringify({ ownerPid: process.pid, backendPid: process.pid }), { mode: 0o600 });
    const restarted = new VaultRuntime({
      root: h.root,
      deployment: { allowedDomains: [], credentialHosts: [] },
      srt: h.runtime.srtStatus,
      provider: { kind: h.runtime.providerKind, supported: true, bootProof: () => true },
    });
    const target = { logicalEnvId: ENV_ID, bootId: restarted.bootId, fenceEpoch: 0 };
    assert.equal(restarted.statusByOperation(RESERVATION).state, 'stop_failed');
    try {
      assert.equal(restarted.available, false);
      assert.equal(
        errorOf(() =>
          restarted.reserve({
            bootId: target.bootId,
            logicalEnvId: 'env_vlt_unrelated',
            operationId: 'other_reserve',
            sessionId: 'other_session',
            rootId: 'other_root',
            generation: 1,
          }),
        ).code,
        'vault_stop_unconfirmed',
      );
      assert.equal((await rejectionOf(restarted.fence(target))).code, 'vault_stop_unconfirmed');
      assert.equal(errorOf(() => restarted.prepare(prepare(restarted))).code, 'vault_stop_unconfirmed');
      assert.equal(restarted.fenceEpoch, 0, '未确认旧 boot 不得修改新 boot 的 epoch');
    } finally {
      unlinkSync(lock);
    }
    assert.equal(restarted.available, true);
    assert.equal((await restarted.fence(target)).closed, false);
    assert.equal(restarted.statusByOperation(RESERVATION).state, 'closed');
    assert.equal(statSync(sandboxRoot).isDirectory(), true);
  });
});

test('hold 仅绑定当前 run 与收据，重复请求不续约，释放后不可恢复', async () => {
  await withHarness(
    async (h) => {
      const started = await startReserved(h);
      const input = {
        logicalEnvId: ENV_ID,
        bootId: h.runtime.bootId,
        generation: 1,
        runId: started.runId!,
        inputId: 'receipt_1',
      };
      for (const wrong of [{ bootId: 'boot_old' }, { generation: 2 }, { runId: 'run_other' }]) {
        assert.equal(errorOf(() => h.runtime.hold('hold', { ...input, ...wrong })).status, 409);
      }
      assert.equal(errorOf(() => h.runtime.hold('hold', { ...input, inputId: '' })).status, 422);
      assert.equal(errorOf(() => h.runtime.hold('renew', input)).code, 'vault_hold_invalid');
      const held = h.runtime.hold('hold', input);
      assert.equal(held?.expiresAt, h.values.now + 60_000);
      assert.equal(held?.renewAfterMs, 20_000);
      h.values.now += 20_000;
      assert.deepEqual(h.runtime.hold('hold', input), held);
      const renewed = h.runtime.hold('renew', input);
      assert.equal(renewed?.expiresAt, h.values.now + 60_000);
      assert.equal(
        errorOf(() => h.runtime.hold('renew', { ...input, inputId: 'receipt_2' })).code,
        'vault_hold_invalid',
      );
      h.values.now += 40_000;
      await h.runtime.sweepIdle();
      assert.equal(h.instances[0]?.closedWith.length, 0);
      assert.equal(h.runtime.hold('release', input), null);
      assert.equal(h.runtime.hold('release', input), null);
      for (const verb of ['renew', 'hold'] as const) {
        assert.equal(errorOf(() => h.runtime.hold(verb, input)).code, 'vault_hold_invalid');
      }
      assert.equal(h.calls.length, 1);
      await h.runtime.sweepIdle();
      assert.equal(h.instances[0]?.closedWith.length, 1);
    },
    { idleMs: 1 },
  );
});

test('到期的 hold 不再防止回收，MCP 在途保护独立持续到响应结束', async () => {
  await withHarness(
    async (h) => {
      const started = await startReserved(h);
      const input = {
        logicalEnvId: ENV_ID,
        bootId: h.runtime.bootId,
        generation: 1,
        runId: started.runId!,
        inputId: 'receipt_1',
      };
      h.runtime.hold('hold', input);
      h.values.now += 59_999;
      await h.runtime.sweepIdle();
      assert.equal(h.instances[0]?.closedWith.length, 0);
      const pending = h.runtime.beginWorkspaceRequest(started.sandboxId, 1, input.runId);
      h.values.now += 1;
      assert.equal(errorOf(() => h.runtime.hold('renew', input)).code, 'vault_hold_invalid');
      assert.equal(errorOf(() => h.runtime.hold('hold', input)).code, 'vault_hold_invalid');
      await h.runtime.sweepIdle();
      assert.equal(h.instances[0]?.closedWith.length, 0);
      pending.release();
      h.values.now += 1;
      await h.runtime.sweepIdle();
      assert.equal(h.instances[0]?.closedWith.length, 1);
      assert.equal(h.runtime.statusByOperation(OPERATION).state, 'closed');
      assert.equal(errorOf(() => h.runtime.hold('renew', input)).code, 'vault_run_mismatch');
      assert.equal(
        errorOf(() => h.runtime.beginWorkspaceRequest(started.sandboxId, 1, input.runId)).code,
        'vault_run_mismatch',
      );
    },
    { idleMs: 1 },
  );
});

test('fence 等待在途 start 与 provider stop 收敛，且同一旧 epoch 不会再次受理', async () => {
  const startEntered = Promise.withResolvers<void>();
  const allowStart = Promise.withResolvers<void>();
  const closeEntered = Promise.withResolvers<void>();
  const allowClose = Promise.withResolvers<void>();
  let closeCalls = 0;
  await withHarness(
    async (h) => {
      const started = startReserved(h);
      await startEntered.promise;
      const input = { logicalEnvId: ENV_ID, bootId: h.runtime.bootId, fenceEpoch: 0 };
      let fenceReturned = false;
      const fence = h.runtime.fence(input).finally(() => {
        fenceReturned = true;
      });
      try {
        assert.equal((await rejectionOf(h.runtime.fence(input))).code, 'vault_fence_stale');
        assert.equal(h.runtime.statusByOperation(OPERATION).state, 'stopping');
        assert.equal(fenceReturned, false);
        assert.equal(closeCalls, 0);
        allowStart.resolve();
        assert.equal((await started).state, 'stopping');
        await closeEntered.promise;
        assert.equal(fenceReturned, false);
        assert.equal(h.runtime.statusByOperation(OPERATION).state, 'stopping');
        const stale = errorOf(() => h.runtime.beginWorkspaceRequest(deriveSandboxId(ENV_ID), 1, 'run_delayed'));
        assert.equal(stale.code, 'vault_run_mismatch');
      } finally {
        allowStart.resolve();
        allowClose.resolve();
        await fence;
      }
      assert.equal((await fence).closed, true);
      assert.equal((await fence).runId, 'run_delayed');
      assert.equal(closeCalls, 1);
      assert.equal(h.runtime.statusByOperation(OPERATION).state, 'closed');
    },
    {
      startSandbox: async (options) => {
        const sandboxRoot = join(options.sandboxesRoot!, options.sandboxId!);
        const instance = new FakeSandboxInstance({
          sandboxId: options.sandboxId!,
          runId: 'run_delayed',
          token: crypto.randomUUID(),
          workspacePath: join(sandboxRoot, 'workspace'),
          sandboxRoot,
          mcpUrl: 'http://127.0.0.1:1/mcp',
        });
        const stop = instance.close.bind(instance);
        instance.close = async (opts) => {
          closeCalls += 1;
          closeEntered.resolve();
          await allowClose.promise;
          await stop(opts);
        };
        startEntered.resolve();
        await allowStart.promise;
        return instance;
      },
    },
  );
});

test('fence、close 与关停失败时保留真实 run 并拒绝旧代理，重试后才确认停止', async () => {
  await withHarness(async (h) => {
    const started = await startReserved(h);
    const instance = h.instances[0]!;
    const stop = instance.close.bind(instance);
    instance.close = async () => {
      throw new Error('stop failed');
    };
    const runId = started.runId!;
    const active = h.runtime.beginWorkspaceRequest(started.sandboxId, 1, runId);
    const input = { logicalEnvId: ENV_ID, bootId: h.runtime.bootId, generation: 1, runId, inputId: 'receipt_1' };
    h.runtime.hold('hold', input);
    try {
      const failed = await rejectionOf(h.runtime.fence({ ...input, fenceEpoch: 0 }));
      assert.equal(failed.status, 503);
      assert.equal(failed.code, 'vault_stop_unconfirmed');
      assert.equal(h.runtime.fenceEpoch, 1);
      assert.equal(active.signal.aborted, true);
      assert.equal(h.runtime.statusByOperation(OPERATION).state, 'stop_failed');
      assert.equal(h.runtime.statusByOperation(OPERATION).runId, runId);
      assert.equal(errorOf(() => h.runtime.hold('renew', input)).code, 'vault_run_mismatch');
      const reserved = h.runtime.statusByOperation(RESERVATION);
      assert.ok('workspacePath' in reserved);
      assert.equal(errorOf(() => bindPlan(h.runtime, reserved, COMPILED_PLAN, 2)).code, 'vault_stop_unconfirmed');
      assert.equal((await rejectionOf(h.runtime.close(input))).code, 'vault_stop_unconfirmed');
      assert.equal((await rejectionOf(h.runtime.closeAll())).code, 'vault_stop_unconfirmed');
      assert.equal(h.runtime.statusByOperation(RESERVATION).runId, runId);
      assert.equal(h.runtime.available, false);
      assert.equal(errorOf(() => h.runtime.prepare(prepare(h.runtime))).code, 'vault_unavailable');
    } finally {
      instance.close = stop;
      active.release();
    }
    assert.equal((await h.runtime.close(input)).closed, true);
    assert.equal(h.runtime.statusByOperation(RESERVATION).runId, null);
  });
});

test('进程丢失立即停止代理与续约，保留 workspace 供 owner 恢复', async () => {
  await withHarness(async (h) => {
    const started = await startReserved(h);
    const input = {
      logicalEnvId: ENV_ID,
      bootId: h.runtime.bootId,
      generation: 1,
      runId: started.runId!,
      inputId: 'receipt_1',
    };
    h.runtime.hold('hold', input);
    const active = h.runtime.beginWorkspaceRequest(started.sandboxId, 1, input.runId);
    try {
      Object.defineProperty(h.instances[0]!, 'state', { get: () => 'failed' });
      assert.equal(errorOf(() => h.runtime.hold('renew', input)).code, 'vault_run_mismatch');
      assert.equal(active.signal.aborted, true);
      assert.equal(h.runtime.statusByOperation(OPERATION).state, 'failed');
      assert.equal((await rejectionOf(h.runtime.sweepIdle())).code, 'vault_stop_unconfirmed');
      assert.equal(h.runtime.statusByOperation(OPERATION).state, 'stop_failed');
      assert.equal(h.runtime.statusBySession(SESSION).quiescent, false);
      assert.equal(h.instances[0]?.closedWith[0]?.deleteData, false);
      assert.equal((h.runtime.status(ENV_ID) as { reservationState: string }).reservationState, 'live');
    } finally {
      active.release();
    }
    await h.runtime.fence({ ...input, fenceEpoch: 0 });
    assert.equal(h.runtime.statusByOperation(OPERATION).state, 'closed');
    assert.equal(h.runtime.statusBySession(SESSION).quiescent, true);
  });
});

test('启动回滚未确认时，fence 不得把它当成未启动或已关闭', async () => {
  await withHarness(
    async (h) => {
      const failed = await rejectionOf(startReserved(h));
      assert.equal(failed.code, 'vault_stop_unconfirmed');
      assert.equal(h.runtime.statusByOperation(OPERATION).state, 'stop_failed');
      const fence = await rejectionOf(
        h.runtime.fence({ logicalEnvId: ENV_ID, bootId: h.runtime.bootId, fenceEpoch: 0 }),
      );
      assert.equal(fence.code, 'vault_stop_unconfirmed');
      assert.equal(h.runtime.statusByOperation(OPERATION).state, 'stop_failed');
    },
    {
      startSandbox: async () => {
        throw new SandboxError('stop_incomplete', 'start cleanup failed');
      },
    },
  );
});

test('closeAll closes every dedicated run without deleting data', async () => {
  await withHarness(async (h) => {
    await startReserved(h);
    await h.runtime.closeAll();
    assert.equal(h.instances[0]?.closedWith.length, 1);
    assert.equal(h.instances[0]?.closedWith[0]?.deleteData, false);
    assert.equal(h.runtime.status(ENV_ID).state, 'closed');
  });
});
