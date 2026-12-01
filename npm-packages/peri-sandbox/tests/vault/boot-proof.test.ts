import assert from 'node:assert/strict';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { deriveSandboxId } from '../../src/instance/options.js';
import type { VaultScopes } from '../../src/runtime/provider.js';
import { providerBootProof } from '../../src/vault/boot-proof.js';
import { VaultReservations } from '../../src/vault/reservations.js';
import { encodeVaultFrame } from '../../src/vault/credentials.js';
import { VaultRuntime, VaultRuntimeError } from '../../src/vault/runtime.js';
import { FakeSandboxInstance } from '../swarm/harness.js';

const logicalEnvId = 'env_vlt_boot_proof';
const reservation = { logicalEnvId, operationId: 'reserve_boot_proof', sessionId: 'sess_boot', rootId: 'root_boot', generation: 4 };
const sandboxId = deriveSandboxId(logicalEnvId);
const stopUnconfirmed = { status: 503, code: 'vault_stop_unconfirmed' };

function fixture(root: string, scopes?: VaultScopes) {
  let launches = 0;
  const runtime = new VaultRuntime({
    root,
    deployment: { allowedDomains: [], credentialHosts: [] },
    srt: { available: true, reason: 'ok', version: '0.0.81', fingerprint: 'a'.repeat(64) },
    provider: { kind: 'linux-process-group', supported: scopes !== undefined, bootProof: providerBootProof(scopes), scopes },
    startSandbox: async () => {
      launches += 1;
      const sandboxRoot = join(root, sandboxId);
      return new FakeSandboxInstance({
        sandboxId,
        runId: `run_boot_${launches}`,
        token: crypto.randomUUID(),
        workspacePath: join(sandboxRoot, 'workspace'),
        sandboxRoot,
        mcpUrl: 'http://127.0.0.1:1/mcp',
      });
    },
  });
  return { runtime, launches: () => launches };
}

// 范围身份记录和预留日志用真实文件；范围内的进程状态由测试替身控制。
test('新 boot 在 provider 确认前既不启动也不重新预留，确认后沿用原 workspace 和 generation', async () => {
  const root = mkdtempSync(join(tmpdir(), 'peri-vault-proof-'));
  let oldScopePopulated = false;
  const scopes: VaultScopes = {
    identity: 'test-cgroup2:original-scope',
    confirmStopped() {
      if (oldScopePopulated) throw new Error('test scope still populated');
    },
  };
  try {
    const previous = fixture(root, scopes).runtime;
    const original = previous.reserve({ ...reservation, bootId: previous.bootId });
    assert.ok(existsSync(join(root, 'vault-scope')));
    assert.ok(existsSync(join(root, 'vault-reservations.json')));

    oldScopePopulated = true;
    const { runtime, launches } = fixture(root, scopes);
    const target = {
      ...reservation,
      sandboxId: original.sandboxId,
      workspacePath: original.workspacePath,
      bootId: runtime.bootId,
      fenceEpoch: 0,
    };
    const plan = runtime.validate({ credentials: [] });
    const prepare = { ...target, operationId: 'start_boot_proof', plan };
    assert.notEqual(runtime.bootId, previous.bootId);
    assert.equal(runtime.available, false);
    assert.equal(runtime.statusByOperation(reservation.operationId).state, 'stop_failed');
    assert.equal(runtime.statusBySession(reservation.sessionId).quiescent, false);
    assert.throws(() => runtime.reserve({ ...target, logicalEnvId: 'env_vlt_unknown' }), stopUnconfirmed);
    assert.throws(() => runtime.prepare(prepare), stopUnconfirmed);
    assert.throws(() => runtime.reconcile({ ...target, plan }), stopUnconfirmed);
    await assert.rejects(runtime.fence(target), stopUnconfirmed);
    await assert.rejects(runtime.close(target), stopUnconfirmed);
    const frame = encodeVaultFrame({});
    await assert.rejects(runtime.start({ ...prepare, permitId: 'permit_old', frame }), stopUnconfirmed);
    assert.ok(frame.every((byte) => byte === 0));
    assert.equal(launches(), 0);

    oldScopePopulated = false;
    assert.equal(runtime.available, true);
    const recovered = runtime.statusBySession(reservation.sessionId);
    assert.deepEqual(recovered, { ...original, bootId: runtime.bootId });
    assert.throws(() => runtime.prepare({ ...prepare, bootId: previous.bootId }), { code: 'vault_boot_mismatch' });
    assert.equal((await runtime.fence(target)).fenceEpoch, 1);
    assert.equal(runtime.statusBySession(reservation.sessionId).quiescent, true);
    runtime.reconcile({ ...target, fenceEpoch: 1, plan });
    const prepared = runtime.prepare({ ...prepare, fenceEpoch: 1 });
    assert.ok('permitId' in prepared);
    const started = await runtime.start({ ...prepare, permitId: prepared.permitId, frame: encodeVaultFrame({}) });
    assert.equal(started.generation, original.generation);
    assert.equal(started.sandboxId, original.sandboxId);
    assert.equal(started.state, 'ready');
    assert.equal(launches(), 1);
    await runtime.closeAll();
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('无 provider 能力、换范围、遗留日志与未知 workspace 都不能授权启动', () => {
  const root = mkdtempSync(join(tmpdir(), 'peri-vault-unproved-'));
  const scopes: VaultScopes = { identity: 'test-cgroup2:scope-a', confirmStopped() {} };
  try {
    const missing = fixture(root).runtime;
    assert.equal(missing.available, false);
    assert.throws(() => missing.reserve({ ...reservation, bootId: missing.bootId }), {
      status: 503, code: 'vault_provider_unsupported',
    });
    assert.equal(existsSync(join(root, 'vault-scope')), false);
    // 遗留部署即使没有活操作或预留，也不能靠旧 kernel 标记升级证明。
    const legacy = join(root, 'vault-kernel-boot');
    writeFileSync(legacy, 'legacy\n', { mode: 0o600 });
    assert.equal(fixture(root, scopes).runtime.available, false);
    rmSync(legacy);
    const journal = join(root, 'vault-reservations.json');
    const legacyJournal = new VaultReservations(root);
    legacyJournal.initialize();
    assert.equal(providerBootProof(scopes)(root, legacyJournal), false);
    assert.equal(existsSync(join(root, 'vault-scope')), false);
    rmSync(journal);
    let current = true;
    const original = fixture(root, { ...scopes, assertCurrent() { if (!current) throw new Error(); } }).runtime;
    assert.equal(original.available, true);
    current = false;
    assert.equal(original.bootConfirmed, false);
    assert.throws(() => original.reserve({ ...reservation, bootId: original.bootId }), stopUnconfirmed);
    const replaced = fixture(root, { ...scopes, identity: 'test-cgroup2:scope-b' }).runtime;
    assert.equal(replaced.available, false);
    assert.throws(() => replaced.reserve({ ...reservation, bootId: replaced.bootId }), stopUnconfirmed);

    mkdirSync(join(root, sandboxId), { mode: 0o700 });
    const restart = fixture(root, scopes).runtime;
    assert.equal(restart.available, true);
    assert.throws(() => restart.reserve({ ...reservation, bootId: restart.bootId }), stopUnconfirmed);
    assert.throws(() => restart.statusByOperation(reservation.operationId), VaultRuntimeError);

    // scope 仍在但日志丢失时，不能用新 boot 将旧 session 当作从未预留。
    const known = fixture(root, scopes).runtime;
    const other = { ...reservation, logicalEnvId: 'env_vlt_known', bootId: known.bootId };
    known.reserve(other);
    rmSync(journal);
    const missingJournal = fixture(root, scopes).runtime;
    assert.equal(missingJournal.available, false);
    assert.throws(() => missingJournal.reserve({ ...other, logicalEnvId: 'env_vlt_replacement', bootId: missingJournal.bootId }), stopUnconfirmed);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
