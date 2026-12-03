import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { PassThrough } from 'node:stream';
import test from 'node:test';
import type { ChildProcessWithoutNullStreams } from 'node:child_process';
import {
  startOrdinarySandboxWithVaultSettings,
  startSandboxWith,
  type BackendFactoryInput,
  type StartSandboxDependencies,
} from '../../src/instance/start.js';
import {
  SandboxError,
  type McpBackendPort,
  type StartSandboxOptions,
  type VaultStartOptions,
} from '../../src/instance/types.js';
import type { Provider, ProviderHandle, ProviderStartOptions } from '../../src/runtime/provider.js';
import { sendVaultFrame } from '../../src/runtime/provider.js';
import { linuxProcessGroupSpawnOptions } from '../../src/runtime/linux-process-group-provider.js';
import { macSpawnOptions } from '../../src/runtime/mac-provider.js';
import { policyFor } from '../../src/runtime/policy.js';
import type { SandboxHttpServer, SandboxHttpServerOptions } from '../../src/server/http.js';
import { decodeVaultFrame } from '../../src/vault/credentials.js';

const MARKER = 'vault-marker-7f3a';
const SANDBOX_ID = `sbx_${'b'.repeat(32)}`;
const ORDINARY_SANDBOX_ID = `sbx_${'c'.repeat(32)}`;
const PROFILE_DOMAINS = ['ordinary.example.org', '*.example.com:443', 'upload.example.net:8443'];
const BARE_VAULT: VaultStartOptions = {
  credentials: [{ name: 'TOKEN_A', injectHosts: ['api.example.com'] }],
  allowedDomains: ['api.example.com:443'],
  credentialEnv: { TOKEN_A: MARKER },
};

class FakeBackend implements McpBackendPort {
  readonly runId: string;
  closed = 0;
  constructor(runId: string) {
    this.runId = runId;
  }
  serverCapabilities() {
    return { tools: {} };
  }
  serverInfo() {
    return { name: 'fake', version: '1' };
  }
  instructions() {
    return undefined;
  }
  async request(): Promise<Record<string, unknown>> {
    return { resultType: 'complete' };
  }
  async notify(): Promise<void> {}
  async subscribe() {
    return {
      honoredFilter: {},
      close: async () => {},
      closed: Promise.resolve('local' as const),
    };
  }
  cancel(): void {}
  async close(): Promise<void> {
    this.closed += 1;
  }
}

class VaultFakeProvider implements Provider {
  readonly kind = 'macos-process-group' as const;
  readonly supportsCredentialEnv: boolean;
  readonly process: ChildProcessWithoutNullStreams;
  readonly starts: ProviderStartOptions[] = [];

  constructor(supportsCredentialEnv = true) {
    this.supportsCredentialEnv = supportsCredentialEnv;
    this.process = Object.assign(new EventEmitter(), {
      stdin: new PassThrough(),
      stdout: new PassThrough(),
      stderr: new PassThrough(),
      pid: 4242,
    }) as unknown as ChildProcessWithoutNullStreams;
  }

  async doctor(): Promise<void> {}

  async start(options: ProviderStartOptions): Promise<ProviderHandle> {
    this.starts.push(options);
    return {
      provider: this.kind,
      unit: null,
      process: this.process,
      stop: async () => undefined,
    };
  }
}

interface Harness {
  root: string;
  provider: VaultFakeProvider;
  deps: StartSandboxDependencies;
}

function harness(provider = new VaultFakeProvider()): Harness {
  const root = realpathSync(mkdtempSync(join(tmpdir(), 'peri-vault-start-')));
  mkdirSync(join(root, 'sandboxes'), { recursive: true, mode: 0o700 });
  const settingsPath = join(root, 'settings.json');
  writeFileSync(
    settingsPath,
    JSON.stringify({
      sandboxesRoot: join(root, 'sandboxes'),
      periPath: process.execPath,
      periSha256: 'a'.repeat(64),
      defaultProfile: 'default',
      profiles: {
        default: {
          allowedDomains: PROFILE_DOMAINS,
          runtimeReadPaths: [],
          memoryMax: '1G',
          tasksMax: 32,
          cpuQuota: '100%',
          vaultCredentialHosts: ['api.example.com'],
        },
      },
    }),
  );
  const caRoot = join(root, 'ca-tmpfs');
  mkdirSync(caRoot, { mode: 0o700 });
  const deps: StartSandboxDependencies = {
    provider,
    verifyRuntime: () => undefined,
    probeWorkspaceConfinement: () => undefined,
    requireVaultCaRoot: () => caRoot,
    backendFactory: (input: BackendFactoryInput) => new FakeBackend(input.runId),
    httpFactory: async (_options: SandboxHttpServerOptions): Promise<SandboxHttpServer> => ({
      url: 'http://127.0.0.1:41000/mcp',
      port: 41000,
      close: async () => undefined,
    }),
  };
  return { root, provider, deps };
}

function optionsFor(root: string, vault: VaultStartOptions | undefined): StartSandboxOptions {
  return {
    settingsPath: join(root, 'settings.json'),
    sandboxId: SANDBOX_ID,
    minFreeBytes: 0,
    ...(vault === undefined ? {} : { vault }),
  };
}

async function errorOf(operation: Promise<unknown>): Promise<SandboxError> {
  try {
    await operation;
  } catch (error) {
    assert.ok(error instanceof SandboxError, `expected a SandboxError, got ${String(error)}`);
    return error;
  }
  assert.fail('expected the operation to fail');
}

async function withHarness(
  operation: (h: Harness) => Promise<void>,
  provider = new VaultFakeProvider(),
): Promise<void> {
  const h = harness(provider);
  try {
    await operation(h);
  } finally {
    rmSync(h.root, { recursive: true, force: true });
  }
}

test('共享配置只把裸域名用于普通 TCP 启动，Vault 启动保留提交的精确端口', async () => {
  await withHarness(async (h) => {
    const settingsPath = join(h.root, 'settings.json');
    const ordinary = await errorOf(startSandboxWith(optionsFor(h.root, undefined), h.deps));
    assert.equal(ordinary.code, 'invalid_options');
    assert.equal(h.provider.starts.length, 0);

    const ordinaryInstance = await startOrdinarySandboxWithVaultSettings(
      {
        sandboxId: ORDINARY_SANDBOX_ID,
        sandboxesRoot: join(h.root, 'sandboxes'),
        settingsPath,
        minFreeBytes: 0,
        allowPeriBinaryDirectory: true,
      },
      h.deps,
    );
    try {
      assert.deepEqual(h.provider.starts[0]?.profile.allowedDomains, ['ordinary.example.org']);
      const policy = JSON.parse(readFileSync(h.provider.starts[0].policyPath, 'utf8'));
      assert.deepEqual(policy.network.allowedDomains, ['ordinary.example.org']);
      assert.equal(policy.network.tlsTerminate, undefined);
    } finally {
      await ordinaryInstance.close();
    }

    const endpoints = ['api.example.com:443', 'upload.example.net:8443'];
    const instance = await startSandboxWith(optionsFor(h.root, { credentials: [], allowedDomains: endpoints }), h.deps);
    try {
      const policy = JSON.parse(readFileSync(h.provider.starts[1].policyPath, 'utf8'));
      assert.deepEqual(policy.network.allowedDomains, endpoints);
    } finally {
      await instance.close();
    }
  });
});

test('startSandbox turns credentialEnv into one frame and never writes a value', async () => {
  await withHarness(async (h) => {
    const instance = await startSandboxWith(optionsFor(h.root, BARE_VAULT), h.deps);
    try {
      assert.equal(h.provider.starts.length, 1);
      const start = h.provider.starts[0];
      assert.ok(start?.credentialFrame instanceof Uint8Array);
      assert.deepEqual(decodeVaultFrame(start.credentialFrame), { TOKEN_A: MARKER });
      const expectedCaRoot = join(h.root, 'ca-tmpfs');
      assert.ok(start.vaultCaDir);
      assert.equal(dirname(start.vaultCaDir), expectedCaRoot);
      assert.match(basename(start.vaultCaDir), new RegExp(`^[a-f0-9]{64}-${instance.runId}$`));
      assert.equal(statSync(start.vaultCaDir).mode & 0o777, 0o700);
      assert.equal(existsSync(join(instance.sandboxRoot, 'vault-ca')), false);
      assert.deepEqual(start.profile.allowedDomains, PROFILE_DOMAINS);

      const policy = readFileSync(join(h.root, 'sandboxes', SANDBOX_ID, 'policy.json'), 'utf8');
      assert.equal(policy.includes(MARKER), false, 'policy leaked the credential value');
      const parsed = JSON.parse(policy) as {
        network: { allowedDomains: string[]; tlsTerminate?: unknown };
        credentials: { envVars: Array<{ name: string; mode: string; injectHosts: string[] }> };
      };
      assert.deepEqual(parsed.network.allowedDomains, ['api.example.com:443']);
      assert.deepEqual(parsed.network.tlsTerminate, {});
      assert.deepEqual(parsed.credentials.envVars, [
        { name: 'TOKEN_A', mode: 'mask', injectHosts: ['api.example.com'] },
      ]);

      // Everything else in the start options is metadata: no value anywhere.
      const { credentialFrame: _frame, ...metadata } = start;
      assert.equal(JSON.stringify(metadata).includes(MARKER), false);
    } finally {
      await instance.close();
    }
    const caDir = h.provider.starts[0].vaultCaDir;
    assert.ok(caDir);
    assert.equal(existsSync(caDir), false);
  });
});

test('空计划仍经 startSandbox 写入拒绝出网的策略并正常关停', async () => {
  await withHarness(async (h) => {
    const instance = await startSandboxWith(optionsFor(h.root, { credentials: [], allowedDomains: [] }), h.deps);
    try {
      assert.equal(instance.state, 'ready');
      assert.equal(h.provider.starts.length, 1);
      const start = h.provider.starts[0];
      assert.equal(start.credentialFrame, undefined);
      assert.equal(start.vaultCaDir, undefined);
      const policy = JSON.parse(readFileSync(start.policyPath, 'utf8')) as {
        network: { deniedResolvedAddresses: string[] };
        credentials?: unknown;
      };
      const { deniedResolvedAddresses, ...network } = policy.network;
      assert.ok(deniedResolvedAddresses.length > 0);
      assert.deepEqual(network, {
        allowedDomains: [],
        deniedDomains: [],
        strictAllowlist: true,
        allowAllUnixSockets: false,
        vaultApprovedAddresses: [],
      });
      assert.equal(policy.credentials, undefined);
    } finally {
      await instance.close();
    }
    assert.equal(instance.state, 'closed');
  });
});

test('CA tmpfs 缺失时专用启动被拒绝，包括无凭据的计划', async () => {
  await withHarness(async (h) => {
    const deps = {
      ...h.deps,
      requireVaultCaRoot: () => {
        throw new SandboxError('vault_provider_unsupported', 'Vault CA tmpfs unavailable.');
      },
    };
    for (const vault of [BARE_VAULT, { credentials: [], allowedDomains: [] }]) {
      const error = await errorOf(startSandboxWith(optionsFor(h.root, vault), deps));
      assert.equal(error.code, 'vault_provider_unsupported');
    }
    assert.equal(h.provider.starts.length, 0);
    assert.equal(existsSync(join(h.root, 'sandboxes', SANDBOX_ID)), false);
    assert.deepEqual(readdirSync(join(h.root, 'ca-tmpfs')), []);
  });
});

test('启动取消后确认停止 provider，并清理该 run 的 CA 目录', async () => {
  await withHarness(async (h) => {
    const controller = new AbortController();
    let stopped = false;
    const start = h.provider.start.bind(h.provider);
    h.provider.start = async (options) => ({
      ...(await start(options)),
      stop: async () => {
        assert.ok(options.vaultCaDir && existsSync(options.vaultCaDir));
        stopped = true;
      },
    });
    const deps = {
      ...h.deps,
      backendFactory: (input: BackendFactoryInput) => {
        controller.abort();
        return new FakeBackend(input.runId);
      },
    };
    const options = { ...optionsFor(h.root, BARE_VAULT), signal: controller.signal };
    const error = await errorOf(startSandboxWith(options, deps));
    assert.equal(error.code, 'start_cancelled');
    assert.equal(stopped, true);
    assert.equal(h.provider.starts.length, 1);
    assert.deepEqual(readdirSync(join(h.root, 'ca-tmpfs')), []);
  });
});

test('startSandbox 拒绝当前部署已收紧的快照端口，不启动 provider', async () => {
  await withHarness(async (h) => {
    const error = await errorOf(
      startSandboxWith(optionsFor(h.root, { credentials: [], allowedDomains: ['api.example.com:8443'] }), h.deps),
    );
    assert.equal(error.code, 'vault_plan_invalid');
    assert.equal(h.provider.starts.length, 0);
  });
});

test('a missing value fails closed before the provider starts', async () => {
  await withHarness(async (h) => {
    const error = await errorOf(startSandboxWith(optionsFor(h.root, { ...BARE_VAULT, credentialEnv: {} }), h.deps));
    assert.equal(error.code, 'credential_unavailable');
    assert.equal(error.message.includes(MARKER), false);
    assert.equal(h.provider.starts.length, 0);
    assert.equal(existsSync(join(h.root, 'sandboxes', SANDBOX_ID, 'policy.json')), false);
  });
});

test('a systemd provider is refused before the SRT patch or any spawn', async () => {
  await withHarness(async (h) => {
    const error = await errorOf(startSandboxWith(optionsFor(h.root, BARE_VAULT), h.deps));
    assert.equal(error.code, 'vault_provider_unsupported');
    assert.equal(error.message.includes(MARKER), false);
    assert.equal(h.provider.starts.length, 0);
  }, new VaultFakeProvider(false));
});

test('a value hidden inside the option shape is a fixed plan error', async () => {
  await withHarness(async (h) => {
    const smuggled = {
      credentials: [{ name: 'TOKEN_A', injectHosts: ['api.example.com'], value: MARKER }],
      allowedDomains: ['api.example.com:443'],
      credentialEnv: { TOKEN_A: MARKER },
    } as unknown as VaultStartOptions;
    const error = await errorOf(startSandboxWith(optionsFor(h.root, smuggled), h.deps));
    assert.equal(error.code, 'vault_plan_invalid');
    assert.equal(error.message.includes(MARKER), false);
    assert.equal(h.provider.starts.length, 0);
  });
});

test('policyFor rejects value-bearing credential options too', async () => {
  await withHarness(async (h) => {
    const sandboxRoot = join(h.root, 'sandboxes', SANDBOX_ID);
    const smuggled = {
      credentials: [{ name: 'TOKEN_A', injectHosts: ['api.example.com'], value: MARKER }],
      allowedDomains: ['api.example.com:443'],
    };
    let caught: unknown;
    try {
      policyFor({
        sandboxesRoot: join(h.root, 'sandboxes'),
        sandboxId: SANDBOX_ID,
        workspacePath: join(sandboxRoot, 'workspace'),
        homePath: join(sandboxRoot, 'home'),
        profile: {
          allowedDomains: ['api.example.com'],
          runtimeReadPaths: [],
          memoryMax: '1G',
          tasksMax: 1,
          cpuQuota: '100%',
          vaultCredentialHosts: ['api.example.com'],
        },
        periPath: process.execPath,
        vault: smuggled as unknown as VaultStartOptions,
      });
    } catch (error) {
      caught = error;
    }
    assert.ok(caught instanceof SandboxError, 'policyFor accepted a value-bearing credential');
    assert.equal(caught.code, 'vault_plan_invalid');
    assert.equal(caught.message.includes(MARKER), false);
  });
});

test('inject hosts must be inside the profile egress and the deployment approval list', async () => {
  await withHarness(async (h) => {
    const unapproved = await errorOf(
      startSandboxWith(
        optionsFor(h.root, {
          ...BARE_VAULT,
          credentials: [{ name: 'TOKEN_A', injectHosts: ['uploads.example.com'] }],
        }),
        h.deps,
      ),
    );
    assert.equal(unapproved.code, 'vault_plan_invalid');
    const outsideCompiled = await errorOf(
      startSandboxWith(
        optionsFor(h.root, {
          ...BARE_VAULT,
          credentials: [{ name: 'TOKEN_A', injectHosts: ['other.example.com'] }],
          allowedDomains: ['api.example.com:443'],
        }),
        h.deps,
      ),
    );
    assert.equal(outsideCompiled.code, 'vault_plan_invalid');
    assert.equal(h.provider.starts.length, 0);
  });
});

test('spawn environments carry the FD marker but never a value', () => {
  const options = {
    sandboxId: SANDBOX_ID,
    runId: 'run_test',
    sandboxesRoot: '/tmp/sandboxes',
    sandboxRoot: '/tmp/sandboxes/sbx',
    workspacePath: '/tmp/sandboxes/sbx/workspace',
    homePath: '/tmp/sandboxes/sbx/home',
    policyPath: '/tmp/sandboxes/sbx/policy.json',
    profile: {
      allowedDomains: ['api.example.com'],
      runtimeReadPaths: [],
      memoryMax: '1G',
      tasksMax: 1,
      cpuQuota: '100%',
      vaultCredentialHosts: ['api.example.com'],
    },
    periPath: process.execPath,
    credentialFrame: new Uint8Array([1, 2, 3]),
    vaultCaDir: '/run/peri-vault-ca/run_fixture',
  } satisfies ProviderStartOptions;
  for (const spawnOptions of [macSpawnOptions(options), linuxProcessGroupSpawnOptions(options)]) {
    assert.equal(spawnOptions.env.PERI_VAULT_STRICT_ENV, '1');
    assert.equal(spawnOptions.env.PERI_VAULT_ENV_FD, '3');
    assert.equal(spawnOptions.env.PERI_VAULT_CA_DIR, '/run/peri-vault-ca/run_fixture');
    assert.equal(JSON.stringify(spawnOptions.env).includes(MARKER), false);
    assert.deepEqual(spawnOptions.stdio, ['pipe', 'pipe', 'pipe', 'pipe']);
  }
  const ordinary = { ...options, credentialFrame: undefined, vaultCaDir: undefined };
  assert.equal('PERI_VAULT_STRICT_ENV' in macSpawnOptions(ordinary).env, false);
  assert.equal('PERI_VAULT_ENV_FD' in linuxProcessGroupSpawnOptions(ordinary).env, false);
});

test('sendVaultFrame writes once to FD 3 and wipes the buffer', async () => {
  const stream = new PassThrough();
  const chunks: Buffer[] = [];
  stream.on('data', (chunk: Buffer) => chunks.push(Buffer.from(chunk)));
  const child = { stdio: [null, null, null, stream] } as unknown as ChildProcessWithoutNullStreams;
  const frame = Buffer.from('PVF1-payload', 'ascii');
  sendVaultFrame(child, frame);
  await new Promise<void>((resolve) => stream.once('end', () => resolve()));
  assert.equal(Buffer.concat(chunks).toString('ascii'), 'PVF1-payload');
  assert.equal(
    frame.every((byte) => byte === 0),
    true,
  );
});

test('sendVaultFrame refuses a missing FD and still wipes the buffer', () => {
  const child = { stdio: [null, null, null, null] } as unknown as ChildProcessWithoutNullStreams;
  const frame = Buffer.from('PVF1-payload', 'ascii');
  assert.throws(
    () => sendVaultFrame(child, frame),
    (error: unknown) => error instanceof SandboxError && error.code === 'start_failed',
  );
  assert.equal(
    frame.every((byte) => byte === 0),
    true,
  );
});
