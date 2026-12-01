import assert from 'node:assert/strict';
import test from 'node:test';
import { SandboxError, type SandboxProfile, type VaultCredentialSpec } from '../../src/instance/types.js';
import {
  MAX_CREDENTIAL_VALUE_BYTES,
  assertVaultOptionShape,
  assertVaultSecretName,
  buildCredentialEnv,
  compileVaultPlan,
  decodeVaultFrame,
  deploymentCovers,
  encodeVaultFrame,
  isVaultLogicalEnvId,
  isValidCredentialValue,
  normalizeCredentialHosts,
  normalizeVaultHost,
  validateVaultPolicy,
} from '../../src/vault/credentials.js';

const MARKER = 'MARKER-VALUE-9f3c';
const DEPLOYMENT = {
  allowedDomains: ['api.example.com', '*.example.org'],
  credentialHosts: ['api.example.com', 'uploads.example.org'],
} as const;

function errorOf(operation: () => unknown): SandboxError {
  try {
    operation();
  } catch (error) {
    assert.ok(error instanceof SandboxError, 'expected a SandboxError');
    return error;
  }
  assert.fail('expected the operation to fail');
}

function profile(overrides: Partial<SandboxProfile> = {}): SandboxProfile {
  return {
    allowedDomains: ['api.example.com', 'uploads.example.org'],
    runtimeReadPaths: ['/usr'],
    memoryMax: '1G',
    tasksMax: 32,
    cpuQuota: '100%',
    vaultCredentialHosts: ['api.example.com', 'uploads.example.org'],
    ...overrides,
  };
}

test('credential names reject runtime-reserved shapes', () => {
  assert.equal(assertVaultSecretName('GITHUB_TOKEN'), 'GITHUB_TOKEN');
  assert.equal(assertVaultSecretName('_private'), '_private');
  for (const name of ['1TOKEN', 'TOKEN-NAME', 'TOKEN NAME', '', '__proto__']) {
    assert.equal(errorOf(() => assertVaultSecretName(name)).code, 'vault_plan_invalid');
  }
  for (const name of [
    'PATH',
    'HTTP_PROXY',
    'NODE_OPTIONS',
    'SSL_CERT_FILE',
    'PERI_ANYTHING',
    'CODEX_KEY',
    'LD_PRELOAD',
  ])
    assert.equal(errorOf(() => assertVaultSecretName(name)).code, 'vault_plan_invalid');
});

test('hosts are exact, lowercase and never wildcard injection targets', () => {
  assert.equal(normalizeVaultHost('API.Example.COM'), 'api.example.com');
  assert.equal(normalizeVaultHost('10.0.0.7'), '10.0.0.7');
  for (const value of [
    '*.example.com',
    'https://api.example.com',
    'api.example.com:443',
    'api.example.com/path',
    'api.example.com.',
    'api..example.com',
    '127.0.0.01',
    '127.1',
    'K.example.com',
  ])
    assert.equal(errorOf(() => normalizeVaultHost(value)).code, 'vault_plan_invalid');
  assert.deepEqual(normalizeCredentialHosts(['API.Example.COM']), ['api.example.com']);
  assert.equal(errorOf(() => normalizeCredentialHosts(['a.example.com', 'A.example.com'])).code, 'vault_plan_invalid');
});

test('deployment wildcards cover strict subdomains only', () => {
  assert.equal(deploymentCovers('*.example.org', 'uploads.example.org', '443'), true);
  assert.equal(deploymentCovers('*.example.org', 'example.org', '443'), false);
  assert.equal(deploymentCovers('api.example.com:443', 'api.example.com', '443'), true);
  assert.equal(deploymentCovers('api.example.com:443', 'api.example.com', '8443'), false);
  assert.equal(deploymentCovers('api.example.com', 'other.example.com', '443'), false);
});

test('a limited plan compiles exact host:443/host:8443 entries and keeps credentials name-only', () => {
  const plan = compileVaultPlan(
    { credentials: [{ name: 'TOKEN_A', networking: 'limited', allowedHosts: ['api.example.com'] }] },
    DEPLOYMENT,
  );
  assert.deepEqual(plan.hosts, ['api.example.com']);
  assert.deepEqual(plan.allowedDomains, ['api.example.com:443', 'api.example.com:8443']);
  assert.deepEqual(plan.credentials, [{ name: 'TOKEN_A', injectHosts: ['api.example.com'] }]);
  assert.equal(JSON.stringify(plan).includes(MARKER), false);
});

test('空挂载编译为显式的无主机、无端口计划', () => {
  const denyAll = { hosts: [], allowedDomains: [], credentials: [] };
  assert.deepEqual(compileVaultPlan({ credentials: [] }, DEPLOYMENT), denyAll);
  assert.deepEqual(compileVaultPlan({ credentials: [], allowedDomains: [] }, DEPLOYMENT), denyAll);
});

test('只编译部署规则允许的 HTTPS 端点，连接不要求注入许可', () => {
  const deployment = {
    allowedDomains: ['api.example.com:443', '*.example.org:8443', 'unused.example.com:80'],
    credentialHosts: [],
  };
  const request = { credentials: [], allowedDomains: ['api.example.com', 'uploads.example.org'] };
  assert.deepEqual(compileVaultPlan(request, deployment), {
    hosts: request.allowedDomains,
    allowedDomains: ['api.example.com:443', 'uploads.example.org:8443'],
    credentials: [],
  });
  for (const host of ['example.org', 'unused.example.com']) {
    assert.equal(
      errorOf(() => compileVaultPlan({ ...request, allowedDomains: [host] }, deployment)).code,
      'vault_plan_invalid',
    );
  }
});

test('plan compilation requires deployment approval for every host', () => {
  assert.equal(
    errorOf(() =>
      compileVaultPlan(
        { credentials: [{ name: 'TOKEN_A', networking: 'limited', allowedHosts: ['evil.example.com'] }] },
        DEPLOYMENT,
      ),
    ).code,
    'vault_plan_invalid',
  );
  assert.equal(
    errorOf(() =>
      compileVaultPlan(
        { credentials: [{ name: 'TOKEN_A', networking: 'limited', allowedHosts: ['api.example.com'] }] },
        { allowedDomains: ['api.example.com'], credentialHosts: [] },
      ),
    ).code,
    'vault_plan_invalid',
  );
});

test('plan compilation refuses unrestricted credentials without an explicit egress list', () => {
  assert.equal(
    errorOf(() => compileVaultPlan({ credentials: [{ name: 'TOKEN_A', networking: 'unrestricted' }] }, DEPLOYMENT))
      .code,
    'vault_plan_invalid',
  );
  const plan = compileVaultPlan(
    {
      credentials: [{ name: 'TOKEN_A', networking: 'unrestricted' }],
      allowedDomains: ['api.example.com'],
    },
    DEPLOYMENT,
  );
  assert.deepEqual(plan.credentials, [{ name: 'TOKEN_A', injectHosts: ['api.example.com'] }]);
});

test('injectHosts must be a subset of the compiled allowedDomains', () => {
  const spec: VaultCredentialSpec[] = [{ name: 'TOKEN_A', injectHosts: ['uploads.example.org'] }];
  assert.equal(
    errorOf(() => validateVaultPolicy(profile(), { credentials: spec, allowedDomains: ['api.example.com:443'] })).code,
    'vault_plan_invalid',
  );
  assert.deepEqual(
    validateVaultPolicy(profile(), { credentials: spec, allowedDomains: ['uploads.example.org:8443'] }),
    spec,
  );
});

test('injectHosts must be inside the profile egress and the deployment approval list', () => {
  const spec: VaultCredentialSpec[] = [{ name: 'TOKEN_A', injectHosts: ['api.example.com'] }];
  const vault = { credentials: spec, allowedDomains: ['api.example.com:443'] };
  assert.equal(
    errorOf(() => validateVaultPolicy(profile({ allowedDomains: [] }), vault)).code,
    'vault_plan_invalid',
  );
  assert.equal(
    errorOf(() => validateVaultPolicy(profile({ vaultCredentialHosts: [] }), vault)).code,
    'vault_plan_invalid',
  );
  assert.equal(
    errorOf(() =>
      validateVaultPolicy(profile(), { ...vault, credentials: [{ name: 'TOKEN_A', injectHosts: ['*.example.com'] }] }),
    ).code,
    'vault_plan_invalid',
  );
});

test('compiled allowedDomains entries must carry port 443 or 8443', () => {
  const spec: VaultCredentialSpec[] = [{ name: 'TOKEN_A', injectHosts: ['api.example.com'] }];
  for (const allowedDomains of [['api.example.com'], ['api.example.com:80']])
    assert.equal(
      errorOf(() => validateVaultPolicy(profile(), { credentials: spec, allowedDomains })).code,
      'vault_plan_invalid',
    );
  assert.deepEqual(
    validateVaultPolicy(profile(), { credentials: spec, allowedDomains: ['api.example.com:8443'] }),
    spec,
  );
});

test('buildCredentialEnv fails closed on a missing declared value', () => {
  const specs: VaultCredentialSpec[] = [
    { name: 'TOKEN_A', injectHosts: ['api.example.com'] },
    { name: 'TOKEN_B', injectHosts: ['api.example.com'] },
  ];
  const error = errorOf(() => buildCredentialEnv(specs, { TOKEN_A: MARKER }));
  assert.equal(error.code, 'credential_unavailable');
  assert.equal(error.message.includes(MARKER), false);
});

test('buildCredentialEnv rejects undeclared names without echoing them', () => {
  const specs: VaultCredentialSpec[] = [{ name: 'TOKEN_A', injectHosts: ['api.example.com'] }];
  const error = errorOf(() => buildCredentialEnv(specs, { TOKEN_A: MARKER, LEAKED_NAME: 'x' }));
  assert.equal(error.code, 'vault_plan_invalid');
  assert.equal(error.message.includes(MARKER), false);
  assert.equal(error.message.includes('LEAKED_NAME'), false);
});

test('credential values are bounded printable ASCII without edge spaces', () => {
  assert.equal(isValidCredentialValue('abc-123_x.y'), true);
  assert.equal(isValidCredentialValue(''), false);
  assert.equal(isValidCredentialValue(' leading'), false);
  assert.equal(isValidCredentialValue('trailing '), false);
  assert.equal(isValidCredentialValue('line\nbreak'), false);
  assert.equal(isValidCredentialValue('táb'), false);
  assert.equal(isValidCredentialValue('a'.repeat(MAX_CREDENTIAL_VALUE_BYTES + 1)), false);
  const error = errorOf(() =>
    buildCredentialEnv([{ name: 'TOKEN_A', injectHosts: ['api.example.com'] }], {
      TOKEN_A: 'a'.repeat(MAX_CREDENTIAL_VALUE_BYTES + 1),
    }),
  );
  assert.equal(error.code, 'credential_unavailable');
});

test('buildCredentialEnv returns the declared values and never includes the marker in errors', () => {
  const specs: VaultCredentialSpec[] = [{ name: 'TOKEN_A', injectHosts: ['api.example.com'] }];
  assert.deepEqual(buildCredentialEnv(specs, { TOKEN_A: MARKER }), { TOKEN_A: MARKER });
  const bad = errorOf(() => buildCredentialEnv(specs, { TOKEN_A: `${MARKER}\n` }));
  assert.equal(bad.code, 'credential_unavailable');
  assert.equal(bad.message.includes(MARKER), false);
});

test('the start frame round-trips names, values and order', () => {
  const values = { TOKEN_A: 'alpha-123', TOKEN_B: 'beta-456' };
  const frame = encodeVaultFrame(values);
  assert.equal(frame.subarray(0, 4).toString('ascii'), 'PVF1');
  assert.equal(frame.readUInt16BE(4), 2);
  assert.equal(frame.readUInt16BE(6), 'TOKEN_A'.length);
  assert.deepEqual(decodeVaultFrame(frame), values);
  assert.deepEqual(Object.keys(decodeVaultFrame(frame)), ['TOKEN_A', 'TOKEN_B']);
  frame.fill(0);
});

function rawEntry(name: string, value: string): Buffer {
  const nameBytes = Buffer.from(name, 'ascii');
  const valueBytes = Buffer.from(value, 'ascii');
  const nameLength = Buffer.alloc(2);
  nameLength.writeUInt16BE(nameBytes.length, 0);
  const valueLength = Buffer.alloc(4);
  valueLength.writeUInt32BE(valueBytes.length, 0);
  return Buffer.concat([nameLength, nameBytes, valueLength, valueBytes]);
}

function rawFrame(entries: Buffer[]): Buffer {
  const header = Buffer.alloc(6);
  header.write('PVF1', 0, 'ascii');
  header.writeUInt16BE(entries.length, 4);
  return Buffer.concat([header, ...entries]);
}

test('the frame decoder rejects every malformed shape', () => {
  const good = encodeVaultFrame({ TOKEN_A: MARKER });
  const cases: Uint8Array[] = [
    Buffer.alloc(0),
    Buffer.from('NOPE', 'ascii'),
    good.subarray(0, good.length - 1),
    Buffer.concat([good, Buffer.from('x')]),
    rawFrame([rawEntry('TOKEN_A', MARKER), rawEntry('TOKEN_A', MARKER)]),
    rawFrame([rawEntry('TOKEN-A', MARKER)]),
  ];
  const badValue = Buffer.from(good);
  badValue[badValue.length - 1] = 0x0a;
  cases.push(badValue);
  const oversized = rawFrame([rawEntry('TOKEN_A', 'a'.repeat(MAX_CREDENTIAL_VALUE_BYTES + 1))]);
  cases.push(oversized);
  for (const frame of cases) {
    const error = errorOf(() => decodeVaultFrame(frame));
    assert.equal(error.code, 'vault_plan_invalid');
    assert.equal(error.message.includes(MARKER), false);
  }
  assert.equal(errorOf(() => decodeVaultFrame(Buffer.alloc(512 * 1024 + 1))).code, 'vault_plan_invalid');
});

test('option shape rejects any value-bearing key', () => {
  const smuggling = {
    credentials: [{ name: 'TOKEN_A', injectHosts: ['api.example.com'], value: MARKER }],
  };
  const error = errorOf(() => assertVaultOptionShape(smuggling));
  assert.equal(error.code, 'vault_plan_invalid');
  assert.equal(error.message.includes(MARKER), false);
  assertVaultOptionShape({ credentials: [{ name: 'TOKEN_A', injectHosts: ['api.example.com'] }] });
  assertVaultOptionShape({
    credentials: [],
    allowedDomains: ['api.example.com:443'],
    credentialEnv: { TOKEN_A: MARKER },
  });
});

test('only env_vlt_ ids are routed to the private vault socket', () => {
  assert.equal(isVaultLogicalEnvId('env_vlt_abc.1-2'), true);
  assert.equal(isVaultLogicalEnvId('env-ordinary'), false);
  assert.equal(isVaultLogicalEnvId('env_vlt'), false);
});
