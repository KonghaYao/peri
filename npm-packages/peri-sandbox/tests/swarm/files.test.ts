import assert from 'node:assert/strict';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import type { TestContext } from 'node:test';
import test from 'node:test';
import { readConfined } from '../../src/swarm/confined-read.js';
import { writeConfined } from '../../src/swarm/confined-write.js';
import { SwarmError, swarmErrorStatus } from '../../src/swarm/errors.js';
import {
  admitWorkspaceWrite,
  listWorkspaceFiles,
  listWorkspaceFilesInProcess,
  MAX_FILE_BYTES,
  MAX_FILE_REQUEST_BYTES,
  validateListingKey,
  type WriteAdmission,
  writeWorkspaceFile,
} from '../../src/swarm/files.js';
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
  const body = JSON.stringify({ path, data });
  return authorized(`${BASE}/v1/sandboxes/${encodeURIComponent(logicalEnvId)}/files`, {
    method: 'POST',
    // A real HTTP client always declares its body size, and write admission
    // charges an undeclared body the full request ceiling.
    headers: { 'content-type': 'application/json', 'content-length': String(Buffer.byteLength(body)) },
    body,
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

function isFileConflict(error: unknown): boolean {
  return error instanceof SwarmError && error.code === 'file_conflict';
}

function isInvalidPath(error: unknown): boolean {
  return error instanceof SwarmError && error.code === 'invalid_file_path';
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

/** Isolated `<root>/<sandboxId>/workspace` layout for in-process read races. */
function confinedLayout(t: TestContext): string {
  const root = mkdtempSync(join(tmpdir(), 'peri-list-layout-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const workspace = join(root, 'sbox-read-race', 'workspace');
  mkdirSync(workspace, { recursive: true, mode: 0o700 });
  return workspace;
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

test('a directory replaced by a symlink after it is opened is refused', (t) => {
  const anchor = mkdtempSync(join(tmpdir(), 'peri-confined-anchor-'));
  const outside = mkdtempSync(join(tmpdir(), 'peri-confined-outside-'));
  const original = process.cwd();
  t.after(() => {
    process.chdir(original);
    rmSync(anchor, { recursive: true, force: true });
    rmSync(outside, { recursive: true, force: true });
  });
  try {
    assert.throws(
      () =>
        writeConfined({
          anchor,
          components: ['sub', 'pwn.txt'],
          bytes: Buffer.from('pwn'),
          hooks: {
            // The opened directory is moved outside and replaced by a symlink
            // to it: `chdir` would follow the link, the identity check must not.
            afterOpen: (component, depth) => {
              if (depth !== 0) return;
              const opened = join(process.cwd(), component);
              const moved = join(outside, 'sub');
              renameSync(opened, moved);
              symlinkSync(moved, opened);
            },
          },
        }),
      isFileConflict,
    );
    assert.equal(existsSync(join(outside, 'sub', 'pwn.txt')), false);
    assert.deepEqual(readdirSync(join(outside, 'sub')), []);
    assert.equal(existsSync(join(anchor, 'sub', 'pwn.txt')), false);
  } finally {
    process.chdir(original);
  }
});

test('a commit into a directory moved outside the workspace is rolled back', (t) => {
  const anchor = mkdtempSync(join(tmpdir(), 'peri-confined-anchor-'));
  const outside = mkdtempSync(join(tmpdir(), 'peri-confined-outside-'));
  const original = process.cwd();
  t.after(() => {
    process.chdir(original);
    rmSync(anchor, { recursive: true, force: true });
    rmSync(outside, { recursive: true, force: true });
  });
  const moved = join(outside, 'sub');
  try {
    assert.throws(
      () =>
        writeConfined({
          anchor,
          components: ['sub', 'keep.txt'],
          bytes: Buffer.from('keep'),
          hooks: { afterCommit: () => renameSync(process.cwd(), moved) },
        }),
      isFileConflict,
    );
    // The target was renamed, then the containing directory escaped; the
    // bridge removes the file again relative to the still-open cwd.
    assert.equal(existsSync(join(moved, 'keep.txt')), false);
    assert.equal(existsSync(join(anchor, 'sub')), false);
  } finally {
    process.chdir(original);
  }
});

test('a rollback leaves a target another writer committed alone', (t) => {
  const anchor = mkdtempSync(join(tmpdir(), 'peri-confined-anchor-'));
  const outside = mkdtempSync(join(tmpdir(), 'peri-confined-outside-'));
  const original = process.cwd();
  t.after(() => {
    process.chdir(original);
    rmSync(anchor, { recursive: true, force: true });
    rmSync(outside, { recursive: true, force: true });
  });
  const moved = join(outside, 'sub');
  try {
    assert.throws(
      () =>
        writeConfined({
          anchor,
          components: ['sub', 'keep.txt'],
          bytes: Buffer.from('first'),
          hooks: {
            afterCommit: () => {
              // Another writer commits its own version of the target with the
              // usual temp + rename, then the directory leaves the workspace
              // so this write's post-commit recheck fails.
              const cwd = process.cwd();
              writeFileSync(join(cwd, 'external.tmp'), 'second');
              renameSync(join(cwd, 'external.tmp'), join(cwd, 'keep.txt'));
              renameSync(cwd, moved);
            },
          },
        }),
      isFileConflict,
    );
    // The rollback compares inodes: the foreign file stays, only this write's
    // own file is ever removed.
    assert.equal(readFileSync(join(moved, 'keep.txt'), 'utf8'), 'second');
    assert.deepEqual(readdirSync(moved), ['keep.txt']);
  } finally {
    process.chdir(original);
  }
});

test('a rollback puts a target replaced after the ownership check back unchanged', (t) => {
  const anchor = mkdtempSync(join(tmpdir(), 'peri-confined-anchor-'));
  const outside = mkdtempSync(join(tmpdir(), 'peri-confined-outside-'));
  const original = process.cwd();
  t.after(() => {
    process.chdir(original);
    rmSync(anchor, { recursive: true, force: true });
    rmSync(outside, { recursive: true, force: true });
  });
  const moved = join(outside, 'sub');
  try {
    assert.throws(
      () =>
        writeConfined({
          anchor,
          components: ['sub', 'keep.txt'],
          bytes: Buffer.from('first'),
          hooks: {
            // The directory leaves the workspace so this write's post-commit
            // recheck fails.
            afterCommit: () => renameSync(process.cwd(), moved),
            beforeCommittedRollback: () => {
              // Another writer replaces the target after the rollback already
              // confirmed the inode, so deleting by path right here would lose
              // that writer's file. The rollback must move the entry aside,
              // re-check it, and put the replacement back. Relative paths
              // reach the moved directory the same way the rollback does:
              // `process.cwd()` still reports the pre-rename path here.
              writeFileSync('third.tmp', 'third');
              renameSync('third.tmp', 'keep.txt');
            },
          },
        }),
      isFileConflict,
    );
    assert.equal(readFileSync(join(moved, 'keep.txt'), 'utf8'), 'third');
    const leftovers = readdirSync(moved).filter((name) => name !== 'keep.txt');
    assert.equal(leftovers.length, 1, `unexpected leftovers: ${leftovers.join(', ')}`);
    const [quarantine] = leftovers as [string];
    assert.match(quarantine, /^\.peri-[a-f0-9]{24}\.tmp$/);
    assert.equal(readFileSync(join(moved, quarantine), 'utf8'), 'third');
  } finally {
    process.chdir(original);
  }
});

test('a rollback never replaces a target created while restoring a foreign entry', (t) => {
  const anchor = mkdtempSync(join(tmpdir(), 'peri-confined-anchor-'));
  const outside = mkdtempSync(join(tmpdir(), 'peri-confined-outside-'));
  const original = process.cwd();
  t.after(() => {
    process.chdir(original);
    rmSync(anchor, { recursive: true, force: true });
    rmSync(outside, { recursive: true, force: true });
  });
  const moved = join(outside, 'sub');
  try {
    assert.throws(
      () =>
        writeConfined({
          anchor,
          components: ['sub', 'keep.txt'],
          bytes: Buffer.from('first'),
          hooks: {
            // The directory leaves the workspace so this write's post-commit
            // recheck fails.
            afterCommit: () => renameSync(process.cwd(), moved),
            beforeCommittedRollback: () => {
              // Writer B replaces the target after the rollback already
              // confirmed the inode; the rollback moves it aside.
              writeFileSync('third.tmp', 'third');
              renameSync('third.tmp', 'keep.txt');
            },
            beforeCommittedRollbackRestore: () => {
              // Writer C commits a new target after B's entry was quarantined;
              // restoring with `rename` would overwrite it.
              writeFileSync('keep.txt', 'fourth');
            },
          },
        }),
      isFileConflict,
    );
    assert.equal(readFileSync(join(moved, 'keep.txt'), 'utf8'), 'fourth');
    const leftovers = readdirSync(moved).filter((name) => name !== 'keep.txt');
    assert.equal(leftovers.length, 1, `unexpected leftovers: ${leftovers.join(', ')}`);
    const [quarantine] = leftovers as [string];
    assert.match(quarantine, /^\.peri-[a-f0-9]{24}\.tmp$/);
    assert.equal(readFileSync(join(moved, quarantine), 'utf8'), 'third');
  } finally {
    process.chdir(original);
  }
});

test('writeConfined creates private directories and a regular file without leftovers', (t) => {
  const anchor = mkdtempSync(join(tmpdir(), 'peri-confined-anchor-'));
  const original = process.cwd();
  t.after(() => {
    process.chdir(original);
    rmSync(anchor, { recursive: true, force: true });
  });
  try {
    writeConfined({
      anchor,
      components: ['nested', 'deeper', 'payload.bin'],
      bytes: Buffer.from([1, 2, 3]),
    });
    const file = join(anchor, 'nested', 'deeper', 'payload.bin');
    assert.deepEqual(readFileSync(file), Buffer.from([1, 2, 3]));
    assert.equal(statSync(file).mode & 0o777, 0o600);
    assert.equal(statSync(join(anchor, 'nested')).mode & 0o777, 0o700);
    assert.equal(statSync(join(anchor, 'nested', 'deeper')).mode & 0o777, 0o700);
    assert.deepEqual(readdirSync(join(anchor, 'nested', 'deeper')), ['payload.bin']);
  } finally {
    process.chdir(original);
  }
});

test('writeConfined rejects non-plain components before touching the filesystem', (t) => {
  const anchor = mkdtempSync(join(tmpdir(), 'peri-confined-anchor-'));
  t.after(() => rmSync(anchor, { recursive: true, force: true }));
  const cases: readonly (readonly string[])[] = [['a', '..', 'b'], ['a/b'], ['a', '.', 'b'], [''], []];
  for (const components of cases) {
    assert.throws(
      () => writeConfined({ anchor, components, bytes: Buffer.from('x') }),
      isInvalidPath,
      components.join(',') === '' ? '(empty)' : components.join(','),
    );
  }
  assert.deepEqual(readdirSync(anchor), []);
});

test('reserved workspace directories match ASCII case-insensitively', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-reserved-case');
  const workspace = workspaceOf(manager, 'env-reserved-case');
  for (const path of [
    '/workspace/.Codex/x',
    '/workspace/.MANAGED-AGENTS/x',
    '/workspace/.Managed-Agents-1/x',
    '/workspace/Outputs',
  ]) {
    const response = await handler(postFile('env-reserved-case', path, base64('x')));
    assert.equal(response.status, 400, path);
    assert.equal(await errorCode(response), 'invalid_file_path', path);
  }
  assert.equal(existsSync(workspace), false);

  for (const path of ['/workspace/Codex/x', '/workspace/Outputs/x', '/workspace/a/CODEX']) {
    const response = await handler(postFile('env-reserved-case', path, base64('x')));
    assert.equal(response.status, 200, path);
  }
  assert.equal(readFileSync(join(workspace, 'Codex', 'x'), 'utf8'), 'x');
  assert.equal(readFileSync(join(workspace, 'Outputs', 'x'), 'utf8'), 'x');
  assert.equal(readFileSync(join(workspace, 'a', 'CODEX'), 'utf8'), 'x');
});

test('near NAME_MAX names are written and over-long names are invalid_file_path', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-name-max');
  const workspace = workspaceOf(manager, 'env-name-max');

  const name240 = 'a'.repeat(240);
  const accepted = await handler(postFile('env-name-max', `/workspace/${name240}`, base64('x')));
  assert.equal(accepted.status, 200);
  assert.equal(readFileSync(join(workspace, name240), 'utf8'), 'x');

  const name300 = 'b'.repeat(300);
  const rejected = await handler(postFile('env-name-max', `/workspace/${name300}`, base64('x')));
  assert.equal(rejected.status, 400);
  assert.equal(await errorCode(rejected), 'invalid_file_path');

  assert.deepEqual(readdirSync(workspace), [name240]);
});

test('list tolerates a directory removed while scanning', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-list-race');
  const workspace = workspaceOf(manager, 'env-list-race');
  mkdirSync(join(workspace, 'gone'), { recursive: true, mode: 0o700 });
  writeFileSync(join(workspace, 'gone', 'stale.txt'), 'stale');
  writeFileSync(join(workspace, 'keep.txt'), 'keep');

  const page = listWorkspaceFilesInProcess(
    workspace,
    { dir: '/workspace', order: 'asc', limit: 20, after: null },
    {
      beforeRead: (absolute) => {
        if (absolute === join(workspace, 'gone')) rmSync(absolute, { recursive: true, force: true });
      },
    },
  );
  assert.deepEqual(page.data, [{ path: '/workspace/keep.txt', sizeBytes: 4 }]);
  assert.equal(page.hasMore, false);

  // The HTTP projection stays a 200 instead of turning the race into a 500.
  const response = await handler(getFiles('env-list-race', '?order=asc'));
  assert.equal(response.status, 200);
  assert.deepEqual(((await response.json()) as FilePage).data, [{ path: '/workspace/keep.txt', sizeBytes: 4 }]);
});

test('list tolerates a directory replaced by a file while scanning', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-list-replaced');
  const workspace = workspaceOf(manager, 'env-list-replaced');
  const target = join(workspace, 'target');
  const moved = join(workspace, 'target-moved');
  mkdirSync(join(target, 'a'), { recursive: true, mode: 0o700 });
  mkdirSync(join(target, 'b'), { recursive: true, mode: 0o700 });
  writeFileSync(join(target, 'a', 'one.txt'), 'one');
  writeFileSync(join(target, 'b', 'two.txt'), 'two');

  // Baseline: a static scan of the filter directory is sorted and unchanged.
  assert.deepEqual(
    (await listWorkspaceFiles(workspace, { dir: '/workspace/target', order: 'asc', limit: 20, after: null })).data,
    [
      { path: '/workspace/target/a/one.txt', sizeBytes: 3 },
      { path: '/workspace/target/b/two.txt', sizeBytes: 3 },
    ],
  );

  // Both children are observed by the `readdir` of `target`; the hook fires on
  // the first child recursion and replaces `target` with a regular file. The
  // walk stays anchored to the opened `target` inode, then the post-listing
  // name check discards the whole subtree because the name no longer resolves
  // to that inode.
  let replaced = false;
  const page = listWorkspaceFilesInProcess(
    workspace,
    { dir: '/workspace/target', order: 'asc', limit: 20, after: null },
    {
      beforeRead: (absolute) => {
        if (replaced || dirname(absolute) !== target) return;
        replaced = true;
        renameSync(target, moved);
        writeFileSync(target, 'replaced');
      },
    },
  );
  assert.equal(replaced, true);
  assert.equal(statSync(target).isFile(), true);

  // The listing is a best-effort snapshot: a directory whose name was swapped
  // while its subtree was read contributes nothing, and the page stays a
  // success instead of surfacing the mutation.
  assert.deepEqual(page, { data: [], hasMore: false, next: null });
});

test('list skips a directory swapped for a symlink before it is opened', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-list-swap-before');
  const workspace = workspaceOf(manager, 'env-list-swap-before');
  const outside = mkdtempSync(join(tmpdir(), 'peri-swarm-outside-'));
  t.after(() => rmSync(outside, { recursive: true, force: true }));
  mkdirSync(join(workspace, 'target'), { recursive: true, mode: 0o700 });
  writeFileSync(join(workspace, 'target', 'legit.txt'), 'ok');
  writeFileSync(join(workspace, 'keep.txt'), 'keep');
  writeFileSync(join(outside, 'secret-host.txt'), 'secret');
  const target = join(workspace, 'target');
  const movedTarget = join(workspace, 'target-moved');
  const original = process.cwd();

  // The hook fires while the parent directory is enumerated, before `target`
  // is opened: `O_NOFOLLOW` sees the replacement and the subtree is skipped.
  let swapped = false;
  const page = listWorkspaceFilesInProcess(
    workspace,
    { dir: '/workspace', order: 'asc', limit: 20, after: null },
    {
      beforeRead: (absolute) => {
        if (swapped || absolute !== target) return;
        swapped = true;
        renameSync(target, movedTarget);
        symlinkSync(outside, target);
      },
    },
  );
  assert.equal(swapped, true);
  assert.deepEqual(page, { data: [{ path: '/workspace/keep.txt', sizeBytes: 4 }], hasMore: false, next: null });
  assert.equal(JSON.stringify(page).includes('secret-host.txt'), false);
  assert.equal(process.cwd(), original);

  // The production child makes the same decision from the same anchored model.
  const response = await handler(getFiles('env-list-swap-before', '?order=asc'));
  assert.equal(response.status, 200);
  const body = (await response.json()) as FilePage;
  assert.equal(
    body.data.some((entry) => entry.path.includes('secret-host.txt')),
    false,
  );
});

test('list skips a directory swapped for a symlink right after it is opened', (t) => {
  const workspace = confinedLayout(t);
  const outside = mkdtempSync(join(tmpdir(), 'peri-swarm-outside-'));
  t.after(() => rmSync(outside, { recursive: true, force: true }));
  const target = join(workspace, 'target');
  mkdirSync(target, { recursive: true, mode: 0o700 });
  writeFileSync(join(target, 'legit.txt'), 'ok');
  writeFileSync(join(workspace, 'keep.txt'), 'keep');
  writeFileSync(join(outside, 'secret-host.txt'), 'secret');
  const original = process.cwd();

  // The descriptor is already pinned to the real directory; the name check
  // before `chdir` sees the symlink and skips the subtree from the parent.
  let opened = false;
  const page = listWorkspaceFilesInProcess(
    workspace,
    { dir: '/workspace', order: 'asc', limit: 20, after: null },
    {
      afterOpen: (component) => {
        if (opened || component !== 'target') return;
        opened = true;
        renameSync(target, join(workspace, 'target-moved'));
        symlinkSync(outside, target);
      },
    },
  );
  assert.equal(opened, true);
  assert.deepEqual(page, { data: [{ path: '/workspace/keep.txt', sizeBytes: 4 }], hasMore: false, next: null });
  assert.equal(JSON.stringify(page).includes('secret-host.txt'), false);
  assert.equal(process.cwd(), original);
});

test('list drops a subtree whose name is swapped while it is listed', (t) => {
  const workspace = confinedLayout(t);
  const outside = mkdtempSync(join(tmpdir(), 'peri-swarm-outside-'));
  t.after(() => rmSync(outside, { recursive: true, force: true }));
  const target = join(workspace, 'target');
  mkdirSync(target, { recursive: true, mode: 0o700 });
  writeFileSync(join(target, 'legit.txt'), 'ok');
  writeFileSync(join(workspace, 'keep.txt'), 'keep');
  writeFileSync(join(outside, 'secret-host.txt'), 'secret');
  const original = process.cwd();

  // The subtree was read from the pinned inode; renaming `target` inside its
  // parent keeps `chdir('..')` anchored, and the post-listing name check then
  // drops every entry collected below it.
  let listed = false;
  const page = listWorkspaceFilesInProcess(
    workspace,
    { dir: '/workspace', order: 'asc', limit: 20, after: null },
    {
      afterList: (absolute) => {
        if (listed || absolute !== target) return;
        listed = true;
        renameSync(target, join(workspace, 'target-moved'));
        symlinkSync(outside, target);
      },
    },
  );
  assert.equal(listed, true);
  assert.deepEqual(page, { data: [{ path: '/workspace/keep.txt', sizeBytes: 4 }], hasMore: false, next: null });
  assert.equal(JSON.stringify(page).includes('secret-host.txt'), false);
  assert.equal(process.cwd(), original);
});

test('list does not follow a static symlinked parent', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-list-static-link');
  const workspace = workspaceOf(manager, 'env-list-static-link');
  const outside = mkdtempSync(join(tmpdir(), 'peri-swarm-outside-'));
  t.after(() => rmSync(outside, { recursive: true, force: true }));
  mkdirSync(workspace, { recursive: true, mode: 0o700 });
  writeFileSync(join(outside, 'secret-host.txt'), 'secret');
  symlinkSync(outside, join(workspace, 'escape'));

  const page = await handler(getFiles('env-list-static-link', '?order=asc'));
  assert.equal(page.status, 200);
  assert.deepEqual(await page.json(), { data: [], hasMore: false, next: null });

  const filtered = await handler(getFiles('env-list-static-link', '?path=%2Fworkspace%2Fescape'));
  assert.equal(filtered.status, 400);
  assert.equal(await errorCode(filtered), 'invalid_file_path');

  // The managed `workspace` level itself must stay a real directory.
  renameSync(workspace, join(dirname(workspace), 'workspace-moved'));
  symlinkSync(outside, workspace);
  const layout = await handler(getFiles('env-list-static-link', '?order=asc'));
  assert.equal(layout.status, 409);
  assert.equal(await errorCode(layout), 'file_conflict');
});

test('pagination crosses a reserved directory that the path filter still rejects', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-list-reserved');
  const workspace = workspaceOf(manager, 'env-list-reserved');
  mkdirSync(join(workspace, '.codex'), { recursive: true, mode: 0o700 });
  writeFileSync(join(workspace, '.codex', 'settings.json'), '{}');
  writeFileSync(join(workspace, 'a.txt'), 'a');

  const seen: string[] = [];
  let cursor: string | null = null;
  for (let pageIndex = 0; pageIndex < 10; pageIndex += 1) {
    const query = `?order=asc&limit=1${cursor === null ? '' : `&page=${encodeURIComponent(cursor)}`}`;
    const response = await handler(getFiles('env-list-reserved', query));
    assert.equal(response.status, 200);
    const body = (await response.json()) as FilePage;
    seen.push(...body.data.map((entry) => entry.path));
    if (!body.hasMore) {
      assert.equal(body.next, null);
      break;
    }
    assert.ok(body.next !== null);
    cursor = body.next;
  }
  assert.deepEqual(seen, ['/workspace/.codex/settings.json', '/workspace/a.txt']);

  const reserved = await handler(getFiles('env-list-reserved', '?path=%2Fworkspace%2F.codex'));
  assert.equal(reserved.status, 400);
  assert.equal(await errorCode(reserved), 'invalid_file_path');
});

test('an over-long filter component is invalid_file_path, not a server error', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-list-name-max');
  const workspace = workspaceOf(manager, 'env-list-name-max');
  mkdirSync(workspace, { recursive: true, mode: 0o700 });

  const long = 'b'.repeat(300);
  const response = await handler(getFiles('env-list-name-max', `?path=${encodeURIComponent(`/workspace/${long}`)}`));
  assert.equal(response.status, 400);
  assert.equal(await errorCode(response), 'invalid_file_path');
});

test('list hides only the write-path temporary name shape', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-list-temp');
  const workspace = workspaceOf(manager, 'env-list-temp');
  mkdirSync(workspace, { recursive: true, mode: 0o700 });
  writeFileSync(join(workspace, `.peri-${'a'.repeat(24)}.tmp`), 'temp');
  writeFileSync(join(workspace, '.peri-xyz.tmp'), 'plain');

  const response = await handler(getFiles('env-list-temp', '?order=asc'));
  assert.equal(response.status, 200);
  assert.deepEqual(((await response.json()) as FilePage).data, [{ path: '/workspace/.peri-xyz.tmp', sizeBytes: 5 }]);
});

test('readConfined enforces its entry budget and restores the cwd', (t) => {
  const workspace = confinedLayout(t);
  mkdirSync(join(workspace, 'many'), { recursive: true, mode: 0o700 });
  for (let index = 0; index < 5; index += 1) writeFileSync(join(workspace, 'many', `f${index}.txt`), 'x');
  const original = process.cwd();

  assert.throws(
    () =>
      readConfined({
        anchor: dirname(dirname(workspace)),
        sandboxId: basename(dirname(workspace)),
        filter: [],
        maxEntries: 3,
      }),
    (error: unknown) => error instanceof SwarmError && error.code === 'file_too_large',
  );
  assert.equal(process.cwd(), original);

  // A throwing hook must not leave the caller's cwd inside the walked tree.
  assert.throws(
    () =>
      listWorkspaceFilesInProcess(
        workspace,
        { dir: '/workspace', order: 'asc', limit: 20, after: null },
        {
          beforeRead: () => {
            throw new Error('hook failed');
          },
        },
      ),
    /hook failed/,
  );
  assert.equal(process.cwd(), original);
});

test('list skips a scan directory renamed between the recheck and chdir', (t) => {
  const workspace = confinedLayout(t);
  const dir = join(workspace, 'dir');
  const moved = join(workspace, 'dir-moved');
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  writeFileSync(join(dir, 'file.txt'), 'file');
  writeFileSync(join(workspace, 'keep.txt'), 'keep');
  const original = process.cwd();

  // The rename lands after `dir` passed the identity recheck and before
  // `chdir('dir')` follows the name. The cwd still names the verified parent,
  // so the vanished subtree is skipped and the request keeps its 200 snapshot;
  // the name created after the parent was enumerated never enters this page.
  let renamed = false;
  const page = listWorkspaceFilesInProcess(
    workspace,
    { dir: '/workspace', order: 'asc', limit: 20, after: null },
    {
      beforeEnter: (component) => {
        if (renamed || component !== 'dir') return;
        renamed = true;
        renameSync(dir, moved);
      },
    },
  );
  assert.equal(renamed, true);
  assert.deepEqual(page, { data: [{ path: '/workspace/keep.txt', sizeBytes: 4 }], hasMore: false, next: null });
  assert.equal(process.cwd(), original);
});

test('list treats a filter directory renamed between the recheck and chdir as an empty page', (t) => {
  const workspace = confinedLayout(t);
  const target = join(workspace, 'target');
  const moved = join(workspace, 'target-moved');
  mkdirSync(target, { recursive: true, mode: 0o700 });
  writeFileSync(join(target, 'file.txt'), 'file');

  // The filter level is opened and rechecked, then its name disappears before
  // `chdir`. The cwd stays on the verified parent, so the missing filter is an
  // empty page instead of a conflict or an internal error.
  let renamed = false;
  const page = listWorkspaceFilesInProcess(
    workspace,
    { dir: '/workspace/target', order: 'asc', limit: 20, after: null },
    {
      beforeEnter: (component) => {
        if (renamed || component !== 'target') return;
        renamed = true;
        renameSync(target, moved);
      },
    },
  );
  assert.equal(renamed, true);
  assert.deepEqual(page, { data: [], hasMore: false, next: null });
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

test('concurrent writes to one path all succeed and the last rename wins', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-concurrent');
  const workspace = workspaceOf(manager, 'env-concurrent');
  const bodies = Array.from({ length: 8 }, (_, index) => `body-${index}`);

  const responses = await Promise.all(
    bodies.map((body) => handler(postFile('env-concurrent', '/workspace/shared.txt', base64(body)))),
  );
  for (const [index, response] of responses.entries()) {
    assert.equal(response.status, 200, bodies[index]);
  }

  const content = readFileSync(join(workspace, 'shared.txt'), 'utf8');
  assert.equal(bodies.includes(content), true, `unexpected content: ${content}`);
  assert.deepEqual(
    readdirSync(workspace).filter((name) => name.startsWith('.peri-')),
    [],
  );
});

test('writes to one target queue behind the active writer and reject the ninth', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-target-queue');
  const workspace = workspaceOf(manager, 'env-target-queue');
  const bodies = Array.from({ length: 8 }, (_, index) => `gated-${index}`);

  let enteredFirst: () => void = () => undefined;
  const firstEntered = new Promise<void>((resolve) => {
    enteredFirst = resolve;
  });
  let releaseGate: () => void = () => undefined;
  const gate = new Promise<void>((resolve) => {
    releaseGate = resolve;
  });

  const first = writeWorkspaceFile(manager, 'env-target-queue', '/workspace/gated.txt', base64(bodies[0]), {
    hooks: {
      beforeSpawn: async () => {
        enteredFirst();
        await gate;
      },
    },
  });
  await firstEntered;
  const queued = bodies
    .slice(1)
    .map((body) => writeWorkspaceFile(manager, 'env-target-queue', '/workspace/gated.txt', base64(body)));
  // A macrotask lets every queued writer take its place in the FIFO, so the
  // ninth write sees a full queue instead of racing the first eight.
  await new Promise((resolve) => setImmediate(resolve));

  const ninth = writeWorkspaceFile(manager, 'env-target-queue', '/workspace/gated.txt', base64('ninth'));
  let timer: ReturnType<typeof setTimeout> | undefined;
  const admitted = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Error('the ninth write was admitted instead of rejected')), 5_000);
  });
  try {
    await assert.rejects(
      Promise.race([ninth, admitted]),
      (error: unknown) => error instanceof SwarmError && error.code === 'write_queue_full',
    );
  } finally {
    // Release before draining: a failed assertion must not leave the first
    // write (and everything queued behind it) admitting forever.
    clearTimeout(timer);
    releaseGate();
    await Promise.allSettled([first, ...queued, ninth]);
  }
  const entries = await Promise.all([first, ...queued]);
  assert.equal(entries.length, 8);
  for (const entry of entries) assert.equal(entry.path, '/workspace/gated.txt');
  const content = readFileSync(join(workspace, 'gated.txt'), 'utf8');
  assert.equal(bodies.includes(content), true, `unexpected content: ${content}`);
  assert.deepEqual(
    readdirSync(workspace).filter((name) => name.startsWith('.peri-')),
    [],
  );
});

test('write admission bounds pending requests and pending bytes', () => {
  const isQueueFull = (error: unknown): boolean => error instanceof SwarmError && error.code === 'write_queue_full';

  const requests: WriteAdmission[] = [];
  try {
    for (let index = 0; index < 64; index += 1) requests.push(admitWorkspaceWrite(1));
    assert.throws(() => admitWorkspaceWrite(1), isQueueFull);
  } finally {
    for (const lease of requests) lease.release();
  }

  const bytes: WriteAdmission[] = [];
  try {
    for (let index = 0; index < 5; index += 1) bytes.push(admitWorkspaceWrite(MAX_FILE_REQUEST_BYTES));
    // An undeclared body is charged the full request ceiling, so the sixth
    // lease (5 x 12 MiB + 12 MiB > 64 MiB) is over budget.
    assert.throws(() => admitWorkspaceWrite(), isQueueFull);
  } finally {
    for (const lease of bytes) lease.release();
  }

  // Release is idempotent and the budget recovers once leases are returned.
  const lease = admitWorkspaceWrite(1);
  lease.release();
  lease.release();
  admitWorkspaceWrite().release();
});

test('a timed-out write is an unknown outcome and releases its locks', async (t) => {
  const { manager, handler } = setup(t);
  await reserve(handler, 'env-write-timeout');
  const workspace = workspaceOf(manager, 'env-write-timeout');

  await assert.rejects(
    writeWorkspaceFile(manager, 'env-write-timeout', '/workspace/slow.txt', base64('slow'), { timeoutMs: 1 }),
    (error: unknown) => error instanceof SwarmError && error.code === 'write_outcome_unknown',
  );
  assert.equal(swarmErrorStatus('write_outcome_unknown'), 503);
  assert.equal(swarmErrorStatus('write_queue_full'), 503);

  // The rejection waits for the killed child to be reaped, so the child slot,
  // the target queue and the manager lease are free only once the process is
  // gone: the same target is writable again and the delete removes a workspace
  // no straggler child can rebuild.
  const accepted = await handler(postFile('env-write-timeout', '/workspace/slow.txt', base64('later')));
  assert.equal(accepted.status, 200);
  assert.equal(readFileSync(join(workspace, 'slow.txt'), 'utf8'), 'later');

  const deleted = await handler(
    authorized(`${BASE}/v1/sandboxes/env-write-timeout?deleteData=true`, { method: 'DELETE' }),
  );
  assert.equal(deleted.status, 200);
  assert.equal(existsSync(workspace), false);
});

test('a delete waits for an in-flight write and the workspace is not rebuilt', async (t) => {
  const { manager, handler } = setup(t);
  await manager.ensure('env-delete-barrier');
  const workspace = workspaceOf(manager, 'env-delete-barrier');

  let entered: () => void = () => undefined;
  const writeEntered = new Promise<void>((resolve) => {
    entered = resolve;
  });
  let continueWrite: () => void = () => undefined;
  const hold = new Promise<void>((resolve) => {
    continueWrite = resolve;
  });

  const write = writeWorkspaceFile(manager, 'env-delete-barrier', '/workspace/inflight.txt', base64('inflight'), {
    hooks: {
      beforeSpawn: async () => {
        entered();
        await hold;
      },
    },
  });
  await writeEntered;

  const deletion = handler(authorized(`${BASE}/v1/sandboxes/env-delete-barrier?deleteData=true`, { method: 'DELETE' }));
  try {
    // The delete is held by the write barrier, not merely slow.
    await new Promise((resolve) => setTimeout(resolve, 100));
    assert.equal(existsSync(workspace), true);
  } finally {
    // Never leave the barrier held, or the delete and the cleanup would wait.
    continueWrite();
  }
  await write;
  const deleted = await deletion;
  assert.equal(deleted.status, 200);

  // Write won: the delete removed the directory afterwards and no later write
  // can re-create it, because the binding is gone.
  assert.equal(existsSync(workspace), false);
  const later = await handler(postFile('env-delete-barrier', '/workspace/later.txt', base64('later')));
  assert.equal(later.status, 404);
  assert.equal(await errorCode(later), 'sandbox_not_found');
  assert.equal(existsSync(workspace), false);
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

test('validateListingKey accepts the longest possible key and rejects one more character', () => {
  // 128 components of NAME_MAX (255), plus their separators and `/workspace`.
  const segments = Array.from({ length: 128 }, () => 'a'.repeat(255));
  const key = `/workspace/${segments.join('/')}`;
  assert.equal(key.length, 32_778);
  assert.deepEqual(validateListingKey(key), segments);
  assert.throws(
    () => validateListingKey(`${key}a`),
    (error: unknown) => error instanceof SwarmError && error.code === 'invalid_request',
  );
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
