/**
 * Record `http-conformance.json`, the S6 Bun → Rust HTTP fixture.
 *
 * The recorder drives the Bun baseline itself
 * (`npm-packages/peri-sandbox/src/swarm/{server,manager}.ts`), not a
 * re-implementation of the wire format: it starts the handler on an ephemeral
 * loopback port and records `method/path → status/headers/normalized JSON`.
 *
 * Usage (from the repository root, Bun + the package's node_modules required):
 *
 *   PERI_SANDBOX_BUN_RECORD=1 bun peri-sandbox-service/tests/fixtures/generate-http-conformance.ts
 *
 * The run is gated behind `PERI_SANDBOX_BUN_RECORD` because it needs Bun and the
 * sandbox package's production dependencies; CI only replays the checked-in
 * fixture with `cargo test -p peri-sandbox --test conformance`.
 *
 * Notes:
 *
 * - The checked-in fixture was recorded with this script against the Bun
 *   baseline (`src/swarm/{server,manager,files}.ts`); re-run it instead of
 *   editing the JSON by hand when the baseline changes.
 * - `write-declared-body-too-large` needs a raw TCP request: `fetch` refuses to
 *   forge `content-length`, so that case is sent over `node:net` and parsed by
 *   hand.
 * - The recorder refuses to run when `src/swarm/files.ts` is missing, so a
 *   partial fixture cannot silently replace the full one.
 */
import { existsSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { connect } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { deriveSandboxId } from '../../../npm-packages/peri-sandbox/src/instance/options.ts';
import { SwarmManager } from '../../../npm-packages/peri-sandbox/src/swarm/manager.ts';
import { createSwarmRequestHandler } from '../../../npm-packages/peri-sandbox/src/swarm/server.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const FIXTURE = join(HERE, 'http-conformance.json');
const FILES_SOURCE = join(HERE, '../../../npm-packages/peri-sandbox/src/swarm/files.ts');
const FALLBACK_HOST = '127.0.0.1:8081';
const TOKEN = 'conformance-token';

interface CaseSpec {
  readonly name: string;
  readonly method: string;
  readonly path: string;
  readonly headers?: Record<string, string>;
  readonly body?: unknown;
  readonly token?: string;
  /** `reserve:<logicalEnvId>` / `tree:<logicalEnvId>` */
  readonly prepare?: readonly string[];
  /** 需要原始 TCP 请求（不可用 `fetch` 伪造 `content-length`）。 */
  readonly raw?: boolean;
}

interface Workspace {
  readonly files: readonly { readonly path: string; readonly contents: string }[];
}

const WORKSPACES: Record<string, Workspace> = {
  'env-files': {
    files: [
      { path: 'a.txt', contents: 'a' },
      { path: 'b.txt', contents: 'bb' },
      { path: 'c.txt', contents: 'ccc' },
    ],
  },
};

const STOPPED_BINDINGS = [
  {
    logicalEnvId: 'env-stopped',
    runId: 'run_aaaaaaaaaaaaaaaaaaaaaaaa',
    lastUsedAt: '2026-12-02T00:00:00.000Z',
  },
];

const PAGE_CURSOR = 'eyJ2IjoxLCJvIjoiYXNjIiwiYSI6Ii93b3Jrc3BhY2UvYi50eHQifQ';

const CASES: readonly CaseSpec[] = [
  { name: 'healthz', method: 'GET', path: '/healthz' },
  {
    name: 'reserve-lazy',
    method: 'POST',
    path: '/v1/sandboxes',
    headers: { 'content-type': 'application/json' },
    body: { logicalEnvId: 'env-reserve', lazy: true },
  },
  {
    name: 'describe-reserved',
    prepare: ['reserve:env-reserve'],
    method: 'GET',
    path: '/v1/sandboxes/env-reserve',
  },
  { name: 'describe-stopped', method: 'GET', path: '/v1/sandboxes/env-stopped' },
  { name: 'describe-unknown', method: 'GET', path: '/v1/sandboxes/env-missing' },
  { name: 'sandboxes-method-not-allowed', method: 'PUT', path: '/v1/sandboxes' },
  { name: 'route-not-found', method: 'GET', path: '/nope' },
  {
    name: 'invalid-body',
    method: 'POST',
    path: '/v1/sandboxes',
    headers: { 'content-type': 'application/json' },
    body: [],
  },
  {
    name: 'invalid-logical-env-id',
    method: 'POST',
    path: '/v1/sandboxes',
    headers: { 'content-type': 'application/json' },
    body: { logicalEnvId: '-bad', lazy: true },
  },
  {
    name: 'vault-id',
    method: 'POST',
    path: '/v1/sandboxes',
    headers: { 'content-type': 'application/json' },
    body: { logicalEnvId: 'env_vlt_conformance', lazy: true },
  },
  { name: 'unauthorized', token: TOKEN, method: 'GET', path: '/v1/sandboxes/env-reserve' },
  {
    name: 'write-envelope',
    prepare: ['reserve:env-write'],
    method: 'POST',
    path: '/v1/sandboxes/env-write/files',
    headers: { 'content-type': 'application/json' },
    body: { path: '/workspace/hello.txt', data: Buffer.from('hello').toString('base64') },
  },
  {
    name: 'write-declared-body-too-large',
    prepare: ['reserve:env-write'],
    raw: true,
    method: 'POST',
    path: '/v1/sandboxes/env-write/files',
    headers: { 'content-type': 'application/json', 'content-length': '12582913' },
  },
  {
    name: 'files-list-page-1',
    prepare: ['reserve:env-files', 'tree:env-files'],
    method: 'GET',
    path: '/v1/sandboxes/env-files/files?order=asc&limit=2',
  },
  {
    name: 'files-list-page-2',
    prepare: ['reserve:env-files', 'tree:env-files'],
    method: 'GET',
    path: `/v1/sandboxes/env-files/files?order=asc&limit=2&page=${PAGE_CURSOR}`,
  },
  { name: 'files-method-not-allowed', method: 'DELETE', path: '/v1/sandboxes/env-files/files' },
  {
    name: 'files-invalid-order',
    prepare: ['reserve:env-files'],
    method: 'GET',
    path: '/v1/sandboxes/env-files/files?order=sideways',
  },
  {
    name: 'files-invalid-cursor',
    prepare: ['reserve:env-files'],
    method: 'GET',
    path: '/v1/sandboxes/env-files/files?page=not-a-cursor',
  },
];

function fail(message: string): never {
  console.error(message);
  process.exit(2);
}

/** 沙箱根目录、origin、时间戳与 run id 是唯一允许归一化的值。 */
function normalize(root: string, origin: string, value: unknown): unknown {
  if (typeof value === 'string') {
    const replaced = value.split(root).join('<root>').split(origin).join('<origin>');
    if (/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/.test(replaced)) return '<timestamp>';
    if (/^run_[0-9a-f]{24}$/.test(replaced)) return '<runId>';
    return replaced;
  }
  if (Array.isArray(value)) return value.map((item) => normalize(root, origin, item));
  if (value !== null && typeof value === 'object')
    return Object.fromEntries(
      Object.entries(value as Record<string, unknown>).map(([key, item]) => [key, normalize(root, origin, item)]),
    );
  return value;
}

/** 原始 HTTP：`fetch` 不允许伪造 `content-length`，声明超限用例必须走 TCP。 */
async function rawPost(
  port: number,
  path: string,
  headers: Record<string, string>,
): Promise<{ status: number; headers: Record<string, string>; body: string }> {
  const raw = await new Promise<string>((resolve, reject) => {
    const socket = connect(port, '127.0.0.1');
    let data = '';
    socket.setEncoding('utf8');
    socket.on('connect', () => {
      const lines = [
        `POST ${path} HTTP/1.1`,
        'Host: 127.0.0.1',
        'Connection: close',
        ...Object.entries(headers).map(([key, value]) => `${key}: ${value}`),
        '',
        '',
      ];
      socket.write(lines.join('\r\n'));
    });
    socket.on('data', (chunk: string) => {
      data += chunk;
    });
    socket.on('end', () => resolve(data));
    socket.on('error', reject);
  });
  const separator = raw.indexOf('\r\n\r\n');
  const head = separator < 0 ? raw : raw.slice(0, separator);
  const lines = head.split('\r\n');
  const status = Number(lines[0]?.split(' ')[1]);
  const parsed: Record<string, string> = {};
  for (const line of lines.slice(1)) {
    const index = line.indexOf(':');
    if (index > 0) parsed[line.slice(0, index).trim().toLowerCase()] = line.slice(index + 1).trim();
  }
  let body = separator < 0 ? '' : raw.slice(separator + 4);
  if (parsed['transfer-encoding'] === 'chunked') body = dechunk(body);
  return { status, headers: parsed, body };
}

function dechunk(body: string): string {
  let output = '';
  let index = 0;
  while (index < body.length) {
    const lineEnd = body.indexOf('\r\n', index);
    if (lineEnd < 0) break;
    const size = Number.parseInt(body.slice(index, lineEnd), 16);
    if (!Number.isFinite(size) || size === 0) break;
    output += body.slice(lineEnd + 2, lineEnd + 2 + size);
    index = lineEnd + 2 + size + 2;
  }
  return output;
}

function seedBindings(root: string): void {
  const bindings: Record<string, unknown> = {};
  for (const binding of STOPPED_BINDINGS) {
    const sandboxId = deriveSandboxId(binding.logicalEnvId);
    bindings[binding.logicalEnvId] = {
      sandboxId,
      workspacePath: join(root, sandboxId, 'workspace'),
      lastRunId: binding.runId,
      lastUsedAt: binding.lastUsedAt,
    };
  }
  writeFileSync(join(root, 'bindings.json'), JSON.stringify({ version: 1, bindings }, null, 2), {
    mode: 0o600,
  });
}

function materialize(root: string, logicalEnvId: string): void {
  const tree = WORKSPACES[logicalEnvId];
  if (tree === undefined) fail(`no workspace fixture for ${logicalEnvId}`);
  const workspace = join(root, deriveSandboxId(logicalEnvId), 'workspace');
  mkdirSync(workspace, { recursive: true, mode: 0o700 });
  for (const file of tree.files) {
    mkdirSync(dirname(join(workspace, file.path)), { recursive: true, mode: 0o700 });
    writeFileSync(join(workspace, file.path), file.contents);
  }
}

async function main(): Promise<void> {
  if (process.env.PERI_SANDBOX_BUN_RECORD !== '1')
    fail('set PERI_SANDBOX_BUN_RECORD=1 to record the Bun HTTP fixture');
  if (!existsSync(FILES_SOURCE))
    fail(
      'src/swarm/files.ts is missing at this checkout: the file bridge cases cannot be recorded. ' +
        'Refusing to write a partial fixture; run this again on a branch with the files routes.',
    );

  const directory = mkdtempSync(join(tmpdir(), 'peri-sandbox-conformance-'));
  const root = join(directory, 'sandboxes');
  mkdirSync(root, { mode: 0o700 });
  // SSH/macOS 上 `/var` 是 `/private/var` 的符号链接；Bun 的服务会把根规范化，
  // 归一化用真实路径，避免绝对路径漏进夹具。
  const normalizedRoot = realpathSync(root);
  try {
    seedBindings(normalizedRoot);
    const manager = new SwarmManager({ root, idleMs: 0 });
    const plain = Bun.serve({
      hostname: '127.0.0.1',
      port: 0,
      idleTimeout: 255,
      fetch: createSwarmRequestHandler({ manager }),
    });
    const authed = Bun.serve({
      hostname: '127.0.0.1',
      port: 0,
      idleTimeout: 255,
      fetch: createSwarmRequestHandler({ manager, token: TOKEN }),
    });
    const cases: unknown[] = [];
    for (const spec of CASES) {
      for (const step of spec.prepare ?? []) {
        if (step.startsWith('reserve:')) await manager.reserve(step.slice('reserve:'.length));
        else if (step.startsWith('tree:')) materialize(root, step.slice('tree:'.length));
        else fail(`unknown prepare step ${step}`);
      }
      const base = spec.token === undefined ? plain : authed;
      const origin = `http://127.0.0.1:${base.port}`;
      let status: number;
      let observed: Record<string, string>;
      let body: unknown;
      if (spec.raw === true) {
        const raw = await rawPost(base.port, spec.path, spec.headers ?? {});
        status = raw.status;
        observed = Object.fromEntries(
          ['content-type', 'allow']
            .map((name) => [name, raw.headers[name]] as const)
            .filter((entry): entry is readonly [string, string] => entry[1] !== undefined),
        );
        body = JSON.parse(raw.body);
      } else {
        const response = await fetch(`${origin}${spec.path}`, {
          method: spec.method,
          headers: spec.headers ?? {},
          ...(spec.body === undefined ? {} : { body: JSON.stringify(spec.body) }),
        });
        status = response.status;
        observed = Object.fromEntries(
          ['content-type', 'allow']
            .map((name) => [name, response.headers.get(name)] as const)
            .filter((entry): entry is readonly [string, string] => entry[1] !== null),
        );
        body = await response.json();
      }
      cases.push({
        name: spec.name,
        ...(spec.prepare === undefined ? {} : { prepare: spec.prepare }),
        ...(spec.token === undefined ? {} : { server: { token: spec.token } }),
        request: {
          method: spec.method,
          path: spec.path,
          ...(spec.headers === undefined ? {} : { headers: spec.headers }),
          ...(spec.body === undefined ? {} : { body: spec.body }),
        },
        response: { status, headers: observed, json: normalize(normalizedRoot, origin, body) },
      });
    }
    plain.stop(true);
    authed.stop(true);
    const document = {
      version: 1,
      source: `recorded from npm-packages/peri-sandbox/src/swarm/server.ts (Bun ${Bun.version})`,
      fallbackHost: FALLBACK_HOST,
      normalization: {
        root: '<root>',
        origin: '<origin>',
        timestamp: '<timestamp>',
        runId: '<runId>',
      },
      stoppedBindings: STOPPED_BINDINGS,
      workspaces: WORKSPACES,
      cases,
    };
    writeFileSync(FIXTURE, `${JSON.stringify(document, null, 2)}\n`);
    console.log(`wrote ${FIXTURE} (${cases.length} cases)`);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

await main();
