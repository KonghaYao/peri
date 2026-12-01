import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { join } from 'node:path';
import { Readable } from 'node:stream';
import test from 'node:test';
import { pathToFileURL } from 'node:url';
import { srtRuntime } from '../../src/runtime/srt.js';

const MARKER = 'vault-marker-7f3a';
const MAX_RESPONSE_BYTES = 1024 * 1024;

interface VaultResponseGuardModule {
  assertVaultModeConfig(config: unknown): void;
  isVaultInjectHeader(name: string): boolean;
  isVaultStrictEnvironment(): boolean;
  guardVaultResponse(res: FakeResponse, upstream: Readable, realValues: readonly string[]): void;
}

class FakeResponse extends EventEmitter {
  status = 0;
  headers: Record<string, string> = {};
  headersSent = false;
  destroyed = false;
  body = Buffer.alloc(0);
  readonly ended: Promise<void>;
  private resolveEnded!: () => void;

  constructor() {
    super();
    this.ended = new Promise<void>((resolve) => {
      this.resolveEnded = resolve;
    });
  }

  writeHead(status: number, headers: Record<string, string> = {}): this {
    this.status = status;
    this.headers = { ...headers };
    this.headersSent = true;
    return this;
  }

  end(body?: Buffer | string): void {
    this.body = body === undefined ? Buffer.alloc(0) : Buffer.from(body);
    this.resolveEnded();
  }

  destroy(): void {
    this.destroyed = true;
  }
}

interface GuardResult {
  status: number;
  headers: Record<string, string>;
  body: string;
}

async function loadModule(): Promise<VaultResponseGuardModule> {
  const root = srtRuntime().packageRoot;
  const module = (await import(pathToFileURL(join(root, 'dist', 'sandbox', 'peri-vault-runtime.js')).href)) as unknown;
  return module as VaultResponseGuardModule;
}

async function guard(
  guarded: VaultResponseGuardModule,
  input: {
    contentType?: string;
    body: Buffer | string;
    headers?: Record<string, string>;
    values?: readonly string[];
  },
): Promise<GuardResult> {
  const bytes = typeof input.body === 'string' ? Buffer.from(input.body, 'utf8') : input.body;
  const upstream = Readable.from(bytes.byteLength === 0 ? [] : [bytes]);
  const headers: Record<string, string> = {
    ...(input.contentType === undefined ? {} : { 'content-type': input.contentType }),
    ...(input.headers ?? {}),
  };
  (upstream as unknown as { headers: Record<string, string>; statusCode: number }).headers = headers;
  (upstream as unknown as { statusCode: number }).statusCode = 200;
  const res = new FakeResponse();
  guarded.guardVaultResponse(res, upstream, input.values ?? [MARKER]);
  await Promise.race([
    res.ended,
    new Promise<void>((_, reject) => setTimeout(() => reject(new Error('guard did not settle')), 5_000)),
  ]);
  return { status: res.status, headers: res.headers, body: res.body.toString('utf8') };
}

test('the response guard forwards only controlled JSON and drops unsafe headers', async () => {
  const guarded = await loadModule();
  const result = await guard(guarded, {
    contentType: 'application/json; charset=utf-8',
    headers: { 'set-cookie': 'session=leak', location: 'https://evil.example.com', 'x-request-id': '1' },
    body: JSON.stringify({ ok: true, note: 'benign' }),
  });
  assert.equal(result.status, 200);
  assert.deepEqual(result.headers, {
    'content-type': 'application/json',
    'content-length': String(Buffer.byteLength(JSON.stringify({ ok: true, note: 'benign' }))),
    'cache-control': 'no-store',
  });
  assert.deepEqual(JSON.parse(result.body), { ok: true, note: 'benign' });
});

test('the response guard refuses plain text that carries a real value', async () => {
  const guarded = await loadModule();
  for (const body of [`token=${MARKER}`, `prefix ${MARKER} suffix`]) {
    const result = await guard(guarded, { contentType: 'text/plain', body });
    assert.equal(result.status, 502);
    assert.equal(result.headers['x-peri-vault-response'], 'refused');
    assert.equal(result.body.includes(MARKER), false);
  }
});

test('the response guard refuses a JSON value or key hit', async () => {
  const guarded = await loadModule();
  for (const body of [
    JSON.stringify({ access_token: MARKER }),
    JSON.stringify({ [MARKER]: true }),
    JSON.stringify({ list: [{ nested: MARKER }] }),
  ]) {
    const result = await guard(guarded, { contentType: 'application/json', body });
    assert.equal(result.status, 502);
    assert.equal(result.body.includes(MARKER), false);
  }
  const benign = await guard(guarded, {
    contentType: 'application/json',
    body: JSON.stringify({ access_token: 'expired' }),
  });
  assert.equal(benign.status, 200);
});

test('the response guard refuses compressed, non-text and malformed responses', async () => {
  const guarded = await loadModule();
  const compressed = await guard(guarded, {
    contentType: 'application/json',
    headers: { 'content-encoding': 'gzip' },
    body: JSON.stringify({ ok: true }),
  });
  assert.equal(compressed.status, 502);
  const html = await guard(guarded, { contentType: 'text/html', body: '<html>ok</html>' });
  assert.equal(html.status, 502);
  const bytes = await guard(guarded, { contentType: 'application/json', body: Buffer.from([0xff, 0xfe, 0xfd]) });
  assert.equal(bytes.status, 502);
  const invalidJson = await guard(guarded, { contentType: 'application/json', body: '{"broken":' });
  assert.equal(invalidJson.status, 502);
  const truncated = await guard(guarded, {
    contentType: 'application/json',
    headers: { 'content-length': '100' },
    body: '{"ok":true}',
  });
  assert.equal(truncated.status, 502);
});

test('the response guard refuses oversize bodies and unsupported media types', async () => {
  const guarded = await loadModule();
  const oversize = await guard(guarded, {
    contentType: 'application/json',
    body: Buffer.alloc(MAX_RESPONSE_BYTES + 1, 0x61),
  });
  assert.equal(oversize.status, 502);
  const declaredOversize = await guard(guarded, {
    contentType: 'application/json',
    headers: { 'content-length': String(MAX_RESPONSE_BYTES + 1) },
    body: '{"ok":true}',
  });
  assert.equal(declaredOversize.status, 502);
  const noType = await guard(guarded, { body: '{"ok":true}' });
  assert.equal(noType.status, 502);
  const binary = await guard(guarded, { contentType: 'application/octet-stream', body: 'ok' });
  assert.equal(binary.status, 502);
});

test('vault strict mode requires TLS termination and whole-value masking', async () => {
  const guarded = await loadModule();
  const previous = process.env.PERI_VAULT_STRICT_ENV;
  process.env.PERI_VAULT_STRICT_ENV = '1';
  try {
    assert.equal(guarded.isVaultStrictEnvironment(), true);
    assert.throws(() =>
      guarded.assertVaultModeConfig({
        network: {},
        credentials: { envVars: [{ name: 'TOKEN_A', mode: 'mask', injectHosts: ['api.example.com'] }] },
      }),
    );
    assert.throws(() =>
      guarded.assertVaultModeConfig({
        network: { tlsTerminate: {} },
        credentials: {
          allowPlaintextInject: true,
          envVars: [{ name: 'TOKEN_A', mode: 'mask', injectHosts: ['api.example.com'] }],
        },
      }),
    );
    assert.throws(() =>
      guarded.assertVaultModeConfig({
        network: { tlsTerminate: {} },
        credentials: { envVars: [{ name: 'TOKEN_A', mode: 'extract', injectHosts: ['api.example.com'] }] },
      }),
    );
    assert.throws(() =>
      guarded.assertVaultModeConfig({
        network: { tlsTerminate: {} },
        credentials: { envVars: [{ name: 'TOKEN_A', mode: 'mask', injectHosts: [] }] },
      }),
    );
    assert.throws(() =>
      guarded.assertVaultModeConfig({
        network: { tlsTerminate: {} },
        credentials: {
          awsPairs: [{ accessKeyIdVar: 'AWS_ACCESS_KEY_ID', secretAccessKeyVar: 'AWS_SECRET_ACCESS_KEY' }],
          envVars: [{ name: 'TOKEN_A', mode: 'mask', injectHosts: ['api.example.com'] }],
        },
      }),
    );
    assert.throws(() =>
      guarded.assertVaultModeConfig({
        network: { tlsTerminate: {} },
        credentials: {
          sigv4: { streaming: 'passthrough' },
          envVars: [{ name: 'TOKEN_A', mode: 'mask', injectHosts: ['api.example.com'] }],
        },
      }),
    );
    guarded.assertVaultModeConfig({
      network: { tlsTerminate: {} },
      credentials: { envVars: [{ name: 'TOKEN_A', mode: 'mask', injectHosts: ['api.example.com'] }] },
    });
  } finally {
    if (previous === undefined) delete process.env.PERI_VAULT_STRICT_ENV;
    else process.env.PERI_VAULT_STRICT_ENV = previous;
  }
  assert.equal(guarded.isVaultStrictEnvironment(), false);
  guarded.assertVaultModeConfig({ network: {} });
});

test('vault mode substitutes only Authorization and X-API-Key headers', async () => {
  const guarded = await loadModule();
  for (const name of ['Authorization', 'authorization', 'X-API-Key', 'x-api-key'])
    assert.equal(guarded.isVaultInjectHeader(name), true, `${name} should be injectable`);
  for (const name of ['Proxy-Authorization', 'Cookie', 'Host', 'X-Custom', 'X-Api-Key-Extra'])
    assert.equal(guarded.isVaultInjectHeader(name), false, `${name} must not be injectable`);
});
