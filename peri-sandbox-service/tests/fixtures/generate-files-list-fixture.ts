/**
 * Generate `files-list-cursor.json`, the cross-implementation cursor fixture for
 * the Rust file bridge (S4).
 *
 * The fixture is produced by the Bun baseline itself
 * (`npm-packages/peri-sandbox/src/swarm/files.ts`, same bytes as commit
 * `b6e844f3`), not by re-implementing the wire format here:
 *
 *   1st pass — writes the tree, the Bun pages and the Bun cursors:
 *     bun peri-sandbox-service/tests/fixtures/generate-files-list-fixture.ts
 *
 *   The Rust test asserts that its `encode_cursor` reproduces `rustCursor` byte
 *   for byte. Put that value into the fixture as
 *     "rustCursor": {"order":"asc","boundary":"/workspace/😀.txt","cursor":"<rust output>"}
 *   and run the generator again; it then decodes the Rust cursor with the Bun
 *   `decodeCursor` and records the page Bun produces when continuing from it
 *   (`rustCursorPage`). That is the Bun → Rust and Rust → Bun direction of the
 *   keyset contract.
 *
 * Run from the workspace root; the temporary tree is removed afterwards.
 */
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import {
  decodeCursor,
  encodeCursor,
  listWorkspaceFiles,
  type FileOrder,
  type WorkspaceFilePage,
} from '../../../npm-packages/peri-sandbox/src/swarm/files.ts';

interface TreeFile {
  readonly path: string;
  readonly contents: string;
}

interface FixtureTree {
  readonly dirs: readonly string[];
  readonly files: readonly TreeFile[];
  readonly symlinks: readonly { readonly path: string; readonly target: string }[];
}

/** Deterministic tree: supplementary plane, E000-FFFF and ASCII case mixed. */
const TREE: FixtureTree = {
  dirs: ['dir', 'dir/sub', '.codex', '😀'],
  files: [
    { path: 'README.md', contents: '1234567' },
    { path: 'a.txt', contents: 'a' },
    { path: 'Z.txt', contents: 'z' },
    { path: '.hidden', contents: 'h' },
    { path: '.peri-notatemp.tmp', contents: 'p' },
    // Write-path temp name: counted by the scan budget, never listed.
    { path: '.peri-0123456789abcdef01234567.tmp', contents: 'temp' },
    { path: '.codex/secret.txt', contents: 's' },
    { path: 'dir/alpha.txt', contents: 'aa' },
    { path: 'dir/beta.txt', contents: 'bbb' },
    { path: 'dir/sub/gamma.txt', contents: 'cccc' },
    { path: '中.txt', contents: '5' },
    { path: '😀.txt', contents: '6' },
    { path: '😀/inner.txt', contents: '7' },
    { path: '\u{e000}.txt', contents: '8' },
    { path: '\u{f8ff}.txt', contents: '10' },
    { path: '\u{fffd}.txt', contents: '9' },
  ],
  symlinks: [
    { path: 'link.txt', target: 'README.md' },
    { path: 'linked-dir', target: 'dir' },
  ],
};

const SANDBOX_ID = 'sbx_0123456789abcdef0123456789abcdef';
const FIXTURE_PATH = join(dirname(fileURLToPath(import.meta.url)), 'files-list-cursor.json');

interface PageRecord {
  readonly dir: string;
  readonly order: FileOrder;
  readonly limit: number;
  readonly page: string | null;
  readonly data: WorkspaceFilePage['data'];
  readonly hasMore: boolean;
  readonly next: string | null;
}

function materialize(root: string): string {
  const workspace = join(root, SANDBOX_ID, 'workspace');
  mkdirSync(workspace, { recursive: true });
  for (const dir of TREE.dirs) mkdirSync(join(workspace, dir), { recursive: true });
  for (const file of TREE.files) {
    const path = join(workspace, file.path);
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, file.contents);
  }
  for (const link of TREE.symlinks) symlinkSync(link.target, join(workspace, link.path));
  return workspace;
}

async function listPage(
  workspace: string,
  dir: string,
  order: FileOrder,
  limit: number,
  page: string | null,
): Promise<PageRecord> {
  const result = await listWorkspaceFiles(workspace, {
    dir,
    order,
    limit,
    after: page === null ? null : decodeCursor(page, order),
  });
  return { dir, order, limit, page, data: result.data, hasMore: result.hasMore, next: result.next };
}

async function main(): Promise<void> {
  const previous: { rustCursor?: { cursor?: string } } = existsSync(FIXTURE_PATH)
    ? (JSON.parse(readFileSync(FIXTURE_PATH, 'utf8')) as { rustCursor?: { cursor?: string } })
    : {};
  const rustCursor = previous.rustCursor?.cursor;
  const root = mkdtempSync(join(tmpdir(), 'peri-files-fixture-'));
  try {
    const workspace = materialize(root);
    const ascFirst = await listPage(workspace, '/workspace', 'asc', 5, null);
    if (ascFirst.next === null) throw new Error('fixture needs at least two ascending pages');
    const pages: PageRecord[] = [
      ascFirst,
      await listPage(workspace, '/workspace', 'asc', 5, ascFirst.next),
      await listPage(workspace, '/workspace', 'desc', 6, null),
      await listPage(workspace, '/workspace/dir', 'asc', 2, null),
    ];

    let rustCursorPage: PageRecord | null = null;
    if (rustCursor !== undefined) {
      const decoded = decodeCursor(rustCursor, 'asc');
      if (decoded.path !== '/workspace/😀.txt')
        throw new Error(`unexpected rust cursor path: ${decoded.path}`);
      rustCursorPage = await listPage(workspace, '/workspace', 'asc', 4, rustCursor);
    }

    const fixture = {
      description:
        'Cross-implementation keyset fixture for GET /v1/sandboxes/{id}/files: tree + Bun pages/cursors + the page Bun produces from the Rust cursor.',
      generatedBy:
        'Bun 1.4.4 + npm-packages/peri-sandbox/src/swarm/files.ts (baseline b6e844f3); command in generate-files-list-fixture.ts',
      sandboxId: SANDBOX_ID,
      tree: TREE,
      pages,
      rustCursor: { order: 'asc', boundary: '/workspace/😀.txt', cursor: rustCursor ?? null },
      rustCursorPage,
    };
    writeFileSync(FIXTURE_PATH, `${JSON.stringify(fixture, null, 2)}\n`);
    process.stdout.write(
      `wrote ${FIXTURE_PATH}\n  bun pages: ${pages.length}\n  bun cursor for rust boundary: ${encodeCursor('asc', '/workspace/😀.txt')}\n  rustCursorPage: ${rustCursorPage === null ? 'pending (set fixture.rustCursor, rerun)' : 'recorded'}\n`,
    );
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

await main();
