import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { SandboxInstance, SandboxProfile, StartSandboxOptions } from '../../src/instance/types.js';
import { policyFor } from '../../src/runtime/policy.js';
import { VaultRuntime, type VaultRuntimeOptions } from '../../src/vault/runtime.js';
import { FakeSandboxInstance } from '../swarm/harness.js';

export const MARKER = crypto.randomUUID();
export const PROFILE: SandboxProfile = {
  allowedDomains: ['api.example.com', 'uploads.example.org'],
  runtimeReadPaths: [],
  memoryMax: '1G',
  tasksMax: 32,
  cpuQuota: '100%',
  vaultCredentialHosts: ['api.example.com', 'uploads.example.org'],
};

export interface Harness {
  readonly root: string;
  readonly runtime: VaultRuntime;
  readonly calls: StartSandboxOptions[];
  readonly valueHandedOff: boolean[];
  readonly instances: FakeSandboxInstance[];
  readonly values: { now: number };
}

function harness(overrides: Partial<VaultRuntimeOptions> = {}): Harness {
  const root = mkdtempSync(join(tmpdir(), 'peri-vault-runtime-'));
  const calls: StartSandboxOptions[] = [];
  const valueHandedOff: boolean[] = [];
  const instances: FakeSandboxInstance[] = [];
  const values = { now: Date.parse('2026-01-01T00:00:00.000Z') };
  const starter = async (options: StartSandboxOptions): Promise<SandboxInstance> => {
    const { vault, ...metadata } = options;
    calls.push({
      ...metadata,
      vault: vault && { credentials: vault.credentials, allowedDomains: vault.allowedDomains },
    });
    valueHandedOff.push(vault?.credentialEnv?.TOKEN_A === MARKER);
    const sandboxesRoot = options.sandboxesRoot ?? '';
    const sandboxId = options.sandboxId ?? '';
    const sandboxRoot = join(sandboxesRoot, sandboxId);
    mkdirSync(sandboxRoot, { recursive: true, mode: 0o700 });
    if (options.vault !== undefined) {
      // 模拟实际启动落盘的元数据，以检查测试标记没有写入文件。
      const policy = policyFor({
        sandboxesRoot,
        sandboxId,
        workspacePath: join(sandboxRoot, 'workspace'),
        homePath: join(sandboxRoot, 'home'),
        profile: PROFILE,
        periPath: process.execPath,
        vault: {
          credentials: options.vault.credentials,
          allowedDomains: options.vault.allowedDomains,
        },
      });
      writeFileSync(join(sandboxRoot, 'policy.json'), policy.json, { mode: 0o600 });
      writeFileSync(
        join(sandboxRoot, 'metadata.json'),
        JSON.stringify({ credentials: options.vault.credentials, allowedDomains: options.vault.allowedDomains }),
        { mode: 0o600 },
      );
    }
    const instance = new FakeSandboxInstance({
      sandboxId,
      runId: `run_fake_${calls.length}`,
      token: crypto.randomUUID(),
      workspacePath: join(sandboxRoot, 'workspace'),
      sandboxRoot,
      mcpUrl: 'http://127.0.0.1:1/mcp',
    });
    instances.push(instance);
    return instance;
  };
  const runtime = new VaultRuntime({
    root,
    deployment: { allowedDomains: PROFILE.allowedDomains, credentialHosts: PROFILE.vaultCredentialHosts ?? [] },
    srt: { available: true, reason: 'ok', version: '0.0.81', fingerprint: 'a'.repeat(64) },
    provider: { kind: 'macos-process-group', supported: true, bootProof: () => true },
    startSandbox: starter,
    now: () => new Date(values.now),
    bootId: 'boot_test_0123456789abcdef0123456789abcdef',
    ...overrides,
  });
  return { root, runtime, calls, valueHandedOff, instances, values };
}

export function withHarness(
  operation: (h: Harness) => Promise<void>,
  overrides: Partial<VaultRuntimeOptions> = {},
): Promise<void> {
  const h = harness(overrides);
  return (async () => {
    try {
      await operation(h);
    } finally {
      await h.runtime.closeAll().catch(() => undefined);
      rmSync(h.root, { recursive: true, force: true });
    }
  })();
}
