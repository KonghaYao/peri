import assert from 'node:assert/strict';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { TestContext } from 'node:test';
import test from 'node:test';
import { MAX_FILE_BYTES } from '../../src/swarm/files.js';
import { SwarmManager } from '../../src/swarm/manager.js';
import { createSwarmRequestHandler, type SwarmRequestHandler } from '../../src/swarm/server.js';
import { createFakeStarter, type FakeStarter, temporarySwarmRoot } from './harness.js';

const BASE = 'http://127.0.0.1:8081';

interface Fixture {
  readonly root: string;
  readonly fake: FakeStarter;
  readonly manager: SwarmManager;
  readonly handler: SwarmRequestHandler;
}

function setup(t: TestContext): Fixture {
  const root = temporarySwarmRoot(t);
  const fake = createFakeStarter();
  const manager = new SwarmManager({ root, startSandbox: fake.start });
  const handler = createSwarmRequestHandler({ manager, token: 'outer-secret' });
  t.after(async () => {
    await manager.closeAll();
  });
  return { root, fake, manager, handler };
}

function authorized(url: string, init: RequestInit = {}): Request {
  return new Request(url, {
    ...init,
    headers: { ...(init.headers as Record<string, string> | undefined), authorization: 'Bearer outer-secret' },
  });
}

function reserveRequest(logicalEnvId: string): Request {
  return authorized(`${BASE}/v1/sandboxes`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ logicalEnvId, lazy: true }),
  });
}

async function reserve(handler: SwarmRequestHandler, logicalEnvId: string): Promise<void> {
  const response = await handler(reserveRequest(logicalEnvId));
  assert.equal(response.status, 200);
}

function postFile(logicalEnvId: string, path: string, data: string): Request {
  return authorized(`${BASE}/v1/sandboxes/${encodeURIComponent(logicalEnvId)}/files`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ path, data }),
  });
}

function getFiles(logicalEnvId: string, query = ''): Request {
  return authorized(`${BASE}/v1/sandboxes/${encodeURIComponent(logicalEnvId)}/files${query}`);
}

function base64(text: string): string {
  return Buffer.from(text).toString('base64');
}

async function errorCode(response: Response): Promise<string> {
  const body = (await response.json()) as { error?: { code?: string } };
  return body.error?.code ?? '';
}

interface FileEntry {
  path: string;
  sizeBytes: number;
}

interface FilePage {
  data: FileEntry[];
  hasMore: boolean;
  next: string | null;
}

interface FileEnvelope {
  file: FileEntry;
}

function workspaceOf(manager: SwarmManager, logicalEnvId: string): string {
  const description = manager.describe(logicalEnvId);
  assert.ok(description !== undefined);
  return description.workspacePath;
}

test('a reserved environment accepts files without starting the sandbox', async (t) => {
  const { fake, manager, handler } = setup(t);
  await reserve(handler, 'env-cold');
  const workspace = workspaceOf(manager, 'env-cold');
  assert.equal(fake.calls.length, 0);

  // A never-started environment lists an empty page instead of allocating a sandbox.
  const empty = await handler(getFiles('env-cold'));
  assert.equal(empty.status, 200);
  assert.deepEqual(await empty.json(), { data: [], hasMore: false, next: null });

  const response = await handler(postFile('env-cold', '/workspace/notes/hello.txt', base64('hello')));
  assert.equal(response.status, 200);
  const body = (await response.json()) as FileEnvelope;
  assert.deepEqual(body, { file: { path: '/workspace/notes/hello.txt', sizeBytes: 5 } });
  assert.equal(JSON.stringify(body).includes(workspace), false);
  assert.equal(readFileSync(join(workspace, 'notes', 'hello.txt'), 'utf8'), 'hello');
  assert.equal(fake.calls.length, 0);
});

test('a stopped environment with only a binding accepts files', async (t) => {
  const { fake, manager, handler } = setup(t);
  const started = await handler(
    authorized(`${BASE}/v1/sandboxes`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ logicalEnvId: 'env-stopped' }),
    }),
  );
  assert.equal(started.status, 200);
  const workspace = workspaceOf(manager, 'env-stopped');
  const closed = await handler(authorized(`${BASE}/v1/sandboxes/env-stopped`, { method: 'DELETE' }));
  assert.equal(closed.status, 200);
  assert.equal(manager.describe('env-stopped')?.state, 'stopped');
  const startsBefore = fake.calls.length;

  const response = await handler(postFile('env-stopped', '/workspace/after-stop.txt', base64('kept')));
  assert.equal(response.status, 200);
  assert.equal(readFileSync(join(workspace, 'after-stop.txt'), 'utf8'), 'kept');
  assert.equal(fake.calls.length, startsBefore);

  const page = await handler(getFiles('env-stopped', '?order=asc'));
  assert.deepEqual(((await page.json()) as FilePage).data, [{ path: '/workspace/after-stop.txt', sizeBytes: 4 }]);
  assert.equal(fake.calls.length, startsBefore);
});

test('invalid workspace paths are rejected with invalid_file_path', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-paths');
  const workspace = workspaceOf(manager, 'env-paths');
  const invalid = [
    '/workspace/../etc/passwd',
    '/workspace/a/../../etc/passwd',
    '/workspace/a//b',
    '/workspace/a/./b',
    '/workspace/a\\b',
    '/workspace/a\u0000b',
    '/workspace/',
    '/workspace/.codex/x',
    '/workspace/.managed-agents/x',
    '/workspace/.managed-agents-1/x',
    '/workspace/outputs',
    '/workspace',
    'etc/passwd',
    '/etc/passwd',
  ];
  for (const path of invalid) {
    const response = await handler(postFile('env-paths', path, base64('x')));
    assert.equal(response.status, 400, path);
    assert.equal(await errorCode(response), 'invalid_file_path', path);
  }
  assert.equal(existsSync(workspace), false);
});

test('symlinked parents and non-regular targets are refused', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-links');
  const workspace = workspaceOf(manager, 'env-links');
  const outside = mkdtempSync(join(tmpdir(), 'peri-swarm-outside-'));
  t.after(() => rmSync(outside, { recursive: true, force: true }));
  mkdirSync(workspace, { recursive: true, mode: 0o700 });

  symlinkSync(outside, join(workspace, 'escape'));
  const throughParent = await handler(postFile('env-links', '/workspace/escape/pwn.txt', base64('pwn')));
  assert.equal(throughParent.status, 409);
  assert.equal(await errorCode(throughParent), 'file_conflict');
  assert.equal(existsSync(join(outside, 'pwn.txt')), false);

  writeFileSync(join(outside, 'victim.txt'), 'victim');
  symlinkSync(join(outside, 'victim.txt'), join(workspace, 'link-file'));
  const throughTarget = await handler(postFile('env-links', '/workspace/link-file', base64('replaced')));
  assert.equal(throughTarget.status, 409);
  assert.equal(await errorCode(throughTarget), 'file_conflict');
  assert.equal(readFileSync(join(outside, 'victim.txt'), 'utf8'), 'victim');

  mkdirSync(join(workspace, 'a-directory'));
  const directoryTarget = await handler(postFile('env-links', '/workspace/a-directory', base64('x')));
  assert.equal(directoryTarget.status, 409);
  assert.equal(await errorCode(directoryTarget), 'file_conflict');

  writeFileSync(join(workspace, 'plain'), 'plain');
  const fileParent = await handler(postFile('env-links', '/workspace/plain/child', base64('x')));
  assert.equal(fileParent.status, 409);
  assert.equal(await errorCode(fileParent), 'file_conflict');
});

test('an existing regular file is replaced atomically', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-overwrite');
  const workspace = workspaceOf(manager, 'env-overwrite');

  const first = await handler(postFile('env-overwrite', '/workspace/replace.txt', base64('one')));
  assert.equal(first.status, 200);
  assert.deepEqual(((await first.json()) as FileEnvelope).file, { path: '/workspace/replace.txt', sizeBytes: 3 });

  const second = await handler(postFile('env-overwrite', '/workspace/replace.txt', base64('second')));
  assert.equal(second.status, 200);
  assert.deepEqual(((await second.json()) as FileEnvelope).file, {
    path: '/workspace/replace.txt',
    sizeBytes: 6,
  });
  assert.equal(readFileSync(join(workspace, 'replace.txt'), 'utf8'), 'second');
  assert.deepEqual(readdirSync(workspace), ['replace.txt']);
});

test('base64 is validated strictly and the decoded size is capped', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-base64');
  const workspace = workspaceOf(manager, 'env-base64');

  for (const data of ['!!!!', 'aGVsbG8', 'aGVs bG8=', 'aGVsbG8===']) {
    const response = await handler(postFile('env-base64', '/workspace/bad.bin', data));
    assert.equal(response.status, 400, data);
    assert.equal(await errorCode(response), 'invalid_request', data);
  }
  assert.equal(existsSync(join(workspace, 'bad.bin')), false);

  const valid = await handler(postFile('env-base64', '/workspace/ok.txt', base64('hello')));
  assert.equal(valid.status, 200);

  const oversized = Buffer.alloc(MAX_FILE_BYTES + 1).toString('base64');
  const tooLarge = await handler(postFile('env-base64', '/workspace/huge.bin', oversized));
  assert.equal(tooLarge.status, 413);
  assert.equal(await errorCode(tooLarge), 'file_too_large');
  assert.equal(existsSync(join(workspace, 'huge.bin')), false);
});

test('listing sorts, filters, paginates and skips symlinks', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-list');
  const workspace = workspaceOf(manager, 'env-list');
  mkdirSync(join(workspace, 'dir'), { recursive: true, mode: 0o700 });
  writeFileSync(join(workspace, 'b.txt'), 'bb');
  writeFileSync(join(workspace, 'a.txt'), 'a');
  writeFileSync(join(workspace, 'dir', 'c.txt'), 'ccc');
  symlinkSync(join(workspace, 'a.txt'), join(workspace, 'linked.txt'));

  const descending = await handler(getFiles('env-list'));
  assert.equal(descending.status, 200);
  const descendingPage = (await descending.json()) as FilePage;
  assert.deepEqual(descendingPage, {
    data: [
      { path: '/workspace/dir/c.txt', sizeBytes: 3 },
      { path: '/workspace/b.txt', sizeBytes: 2 },
      { path: '/workspace/a.txt', sizeBytes: 1 },
    ],
    hasMore: false,
    next: null,
  });
  assert.equal(JSON.stringify(descendingPage).includes(workspace), false);

  const ascending = await handler(getFiles('env-list', '?order=asc'));
  const ascendingPage = (await ascending.json()) as FilePage;
  assert.deepEqual(
    ascendingPage.data.map((entry) => entry.path),
    ['/workspace/a.txt', '/workspace/b.txt', '/workspace/dir/c.txt'],
  );

  const filtered = await handler(getFiles('env-list', '?path=%2Fworkspace%2Fdir'));
  assert.deepEqual(((await filtered.json()) as FilePage).data, [{ path: '/workspace/dir/c.txt', sizeBytes: 3 }]);

  const missingDir = await handler(getFiles('env-list', '?path=%2Fworkspace%2Fmissing'));
  assert.equal(missingDir.status, 200);
  assert.deepEqual(await missingDir.json(), { data: [], hasMore: false, next: null });

  const filePath = await handler(getFiles('env-list', '?path=%2Fworkspace%2Fa.txt'));
  assert.equal(filePath.status, 400);
  assert.equal(await errorCode(filePath), 'invalid_file_path');

  const linkPath = await handler(getFiles('env-list', '?path=%2Fworkspace%2Flinked.txt'));
  assert.equal(linkPath.status, 400);
  assert.equal(await errorCode(linkPath), 'invalid_file_path');

  const traversal = await handler(getFiles('env-list', '?path=%2Fworkspace%2F..%2Fetc'));
  assert.equal(traversal.status, 400);
  assert.equal(await errorCode(traversal), 'invalid_file_path');

  const seen: string[] = [];
  let cursor: string | null = null;
  for (let pageIndex = 0; pageIndex < 10; pageIndex += 1) {
    const query = `?order=asc&limit=1${cursor === null ? '' : `&page=${encodeURIComponent(cursor)}`}`;
    const response = await handler(getFiles('env-list', query));
    assert.equal(response.status, 200);
    const pageBody = (await response.json()) as FilePage;
    seen.push(...pageBody.data.map((entry) => entry.path));
    if (!pageBody.hasMore) {
      assert.equal(pageBody.next, null);
      break;
    }
    assert.ok(pageBody.next !== null);
    cursor = pageBody.next;
  }
  assert.deepEqual(seen, ['/workspace/a.txt', '/workspace/b.txt', '/workspace/dir/c.txt']);

  const firstPage = (await (await handler(getFiles('env-list', '?order=asc&limit=1'))).json()) as FilePage;
  assert.ok(firstPage.next !== null);
  const mismatched = await handler(getFiles('env-list', `?order=desc&page=${encodeURIComponent(firstPage.next)}`));
  assert.equal(mismatched.status, 400);
  assert.equal(await errorCode(mismatched), 'invalid_request');

  for (const query of ['?page=not-a-cursor', '?order=sideways', '?limit=0', '?limit=101', '?limit=1.5']) {
    const response = await handler(getFiles('env-list', query));
    assert.equal(response.status, 400, query);
    assert.equal(await errorCode(response), 'invalid_request', query);
  }
});

test('file routes report sandbox_not_found for unknown environments', async (t) => {
  const { handler } = setup(t);

  const missingPost = await handler(postFile('env-missing', '/workspace/a.txt', base64('x')));
  assert.equal(missingPost.status, 404);
  assert.equal(await errorCode(missingPost), 'sandbox_not_found');

  const missingGet = await handler(getFiles('env-missing'));
  assert.equal(missingGet.status, 404);
  assert.equal(await errorCode(missingGet), 'sandbox_not_found');
});

test('file routes require the bearer token and reject unsupported methods', async (t) => {
  const { handler } = setup(t);
  await reserve(handler, 'env-guard');

  const unauthorized = await handler(
    new Request(`${BASE}/v1/sandboxes/env-guard/files?path=%2Fworkspace`, { method: 'GET' }),
  );
  assert.equal(unauthorized.status, 401);

  const put = await handler(
    authorized(`${BASE}/v1/sandboxes/env-guard/files`, {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ path: '/workspace/a.txt', data: base64('x') }),
    }),
  );
  assert.equal(put.status, 405);
});
