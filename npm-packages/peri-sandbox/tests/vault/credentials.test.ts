import assert from 'node:assert/strict';
import test from 'node:test';
import { SandboxError, type SandboxProfile, type VaultCredentialSpec } from '../../src/instance/types.js';
import {
  MAX_CREDENTIAL_VALUE_BYTES,
  assertVaultOptionShape,
  assertVaultSecretName,
  buildCredentialEnv,
  deploymentCovers,
  encodeVaultFrame,
  isValidCredentialValue,
  normalizeVaultHost,
  validateVaultPolicy,
} from '../../src/vault/credentials.js';

const MARKER = 'MARKER-VALUE-9f3c';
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
});

test('deployment wildcards cover strict subdomains only', () => {
  assert.equal(deploymentCovers('*.example.org', 'uploads.example.org', '443'), true);
  assert.equal(deploymentCovers('*.example.org', 'example.org', '443'), false);
  assert.equal(deploymentCovers('api.example.com:443', 'api.example.com', '443'), true);
  assert.equal(deploymentCovers('api.example.com:443', 'api.example.com', '8443'), false);
  assert.equal(deploymentCovers('api.example.com', 'other.example.com', '443'), false);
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
  assert.equal(errorOf(() => validateVaultPolicy(profile({ allowedDomains: [] }), vault)).code, 'vault_plan_invalid');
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

test('the start frame encodes names and values in policy order', () => {
  const values = { TOKEN_A: 'alpha-123', TOKEN_B: 'beta-456' };
  const frame = encodeVaultFrame(values);
  assert.deepEqual(
    frame,
    Buffer.concat([
      Buffer.from([0x50, 0x56, 0x46, 0x31, 0, 2, 0, 7]),
      Buffer.from('TOKEN_A'),
      Buffer.from([0, 0, 0, 9]),
      Buffer.from('alpha-123'),
      Buffer.from([0, 7]),
      Buffer.from('TOKEN_B'),
      Buffer.from([0, 0, 0, 8]),
      Buffer.from('beta-456'),
    ]),
  );
  frame.fill(0);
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
