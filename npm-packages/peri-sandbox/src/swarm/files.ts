import { spawn } from 'node:child_process';
import { type Dirent, existsSync, lstatSync, readdirSync, type Stats } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { sandboxIdPattern } from '../instance/options.js';
import { SwarmError } from './errors.js';
import type { SwarmManager } from './manager.js';

/**
 * Decoded-bytes ceiling of the bridge. The gateway rejects above 4 MiB first;
 * this is the second gate and the one the bridge itself promises.
 */
export const MAX_FILE_BYTES = 8 * 1024 * 1024;
/** Directory entries one list call may visit; exceeding it is `413 file_too_large`. */
export const MAX_LIST_ENTRIES = 50_000;
export const MAX_WORKSPACE_PATH_LENGTH = 4096;
export const MAX_WORKSPACE_SEGMENTS = 128;
/** Logical root of the environment file API; never a physical path. */
export const WORKSPACE_ROOT = '/workspace';
export const DEFAULT_LIST_LIMIT = 20;
export const MAX_LIST_LIMIT = 100;

export type FileOrder = 'asc' | 'desc';

export interface WorkspaceFileEntry {
  readonly path: string;
  readonly sizeBytes: number;
}

export interface WorkspaceFilePage {
  readonly data: readonly WorkspaceFileEntry[];
  readonly hasMore: boolean;
  readonly next: string | null;
}

/** Keyset position of one page; `order` binds the cursor to its sort direction. */
export interface FileCursor {
  readonly version: 1;
  readonly order: FileOrder;
  readonly path: string;
}

export interface ListWorkspaceFilesOptions {
  /** Logical directory under `/workspace`; `/workspace` itself is allowed. */
  readonly dir: string;
  readonly order: FileOrder;
  readonly limit: number;
  /** Last path of the previous page, exclusive. */
  readonly after: FileCursor | null;
}

/**
 * Standard base64 only. `Buffer.from(value, 'base64')` silently drops invalid
 * characters and stops at missing padding, so validation cannot be delegated
 * to it. The check is iterative: a regexp over an 8 MiB payload overflows the
 * V8 regexp stack before it can report the size limit.
 */
function isStandardBase64(value: string): boolean {
  if (value.length % 4 !== 0) return false;
  const padding = value.endsWith('==') ? 2 : value.endsWith('=') ? 1 : 0;
  const dataLength = value.length - padding;
  for (let index = 0; index < dataLength; index += 1) {
    const code = value.charCodeAt(index);
    const alphabet =
      (code >= 0x41 && code <= 0x5a) ||
      (code >= 0x61 && code <= 0x7a) ||
      (code >= 0x30 && code <= 0x39) ||
      code === 0x2b ||
      code === 0x2f;
    if (!alphabet) return false;
  }
  for (let index = dataLength; index < value.length; index += 1) {
    if (value.charCodeAt(index) !== 0x3d) return false;
  }
  return true;
}

const BASE64URL = /^[A-Za-z0-9_-]+$/;

function invalidPath(): never {
  throw new SwarmError('invalid_file_path', 'path must be a plain file path under /workspace.');
}

function layoutConflict(): never {
  throw new SwarmError('file_conflict', 'workspace layout is not a managed directory.');
}

/** ASCII-only fold, matching the gateway's `to_ascii_lowercase`. */
function asciiLower(value: string): string {
  return value.replace(/[A-Z]/g, (character) => character.toLowerCase());
}

/**
 * Validate a logical workspace path and return its relative components.
 *
 * Mirrors the official SDK `validateAgentFilePath` rules (starting slash,
 * no backslash/NUL, no empty/`.`/`..` component, reserved first component,
 * no `/workspace/outputs`) plus the bridge's length and component budgets.
 * `allowRoot` admits exactly `/workspace` for list requests.
 *
 * The reserved-directory comparison is ASCII case-insensitive and folds only
 * `A-Z`. That is stricter than the official SDK (which matches exactly): on a
 * case-insensitive APFS volume `.Codex` is the same physical directory as
 * `.codex`, so the gateway and the bridge must reject both spellings.
 */
export function validateWorkspacePath(path: string, options: { allowRoot?: boolean } = {}): readonly string[] {
  if (path.length === 0 || path.length > MAX_WORKSPACE_PATH_LENGTH) invalidPath();
  if (path.includes('\\') || path.includes('\0')) invalidPath();
  if (path === WORKSPACE_ROOT) {
    if (options.allowRoot === true) return [];
    invalidPath();
  }
  if (!path.startsWith(`${WORKSPACE_ROOT}/`)) invalidPath();
  const parts = path.split('/');
  // Includes the `workspace` component: a trailing slash leaves an empty last part.
  if (parts.slice(1).some((part) => part === '' || part === '.' || part === '..')) invalidPath();
  const segments = parts.slice(2);
  if (segments.length === 0 || segments.length > MAX_WORKSPACE_SEGMENTS) invalidPath();
  const first = asciiLower(segments[0] ?? '');
  if (first === '.codex' || first === '.managed-agents' || first.startsWith('.managed-agents-')) invalidPath();
  if (asciiLower(path) === `${WORKSPACE_ROOT}/outputs`) invalidPath();
  return segments;
}

function logicalPath(segments: readonly string[]): string {
  return segments.length === 0 ? WORKSPACE_ROOT : `${WORKSPACE_ROOT}/${segments.join('/')}`;
}

/**
 * Physical workspace root of one logical environment.
 *
 * Only the managed layout `<manager.root>/<sandboxId>/workspace` is served.
 * The workspace path recorded in `bindings.json` is not trusted: the bindings
 * schema only requires an absolute path, so an edited file could redirect the
 * file API outside the managed root. The sandbox id is re-checked here as well;
 * `join` would otherwise accept `..` in an edited binding.
 */
function managedWorkspace(
  manager: SwarmManager,
  logicalEnvId: string,
): { readonly sandboxId: string; readonly workspaceRoot: string } {
  const description = manager.describe(logicalEnvId);
  if (description === undefined) throw new SwarmError('sandbox_not_found', 'sandbox is not running.');
  if (!sandboxIdPattern.test(description.sandboxId))
    throw new SwarmError('file_conflict', 'workspace layout is not managed by this bridge.');
  const workspaceRoot = join(manager.root, description.sandboxId, 'workspace');
  if (description.workspacePath !== workspaceRoot)
    throw new SwarmError('file_conflict', 'workspace layout is not managed by this bridge.');
  return { sandboxId: description.sandboxId, workspaceRoot };
}

export function resolveWorkspace(manager: SwarmManager, logicalEnvId: string): string {
  return managedWorkspace(manager, logicalEnvId).workspaceRoot;
}

/** Strict base64 decode with the bridge's decoded-size ceiling applied before allocation. */
export function decodeFileData(data: string): Buffer {
  if (!isStandardBase64(data)) throw new SwarmError('invalid_request', 'data must be standard base64.');
  const padding = data.endsWith('==') ? 2 : data.endsWith('=') ? 1 : 0;
  const decodedSize = (data.length / 4) * 3 - padding;
  if (decodedSize > MAX_FILE_BYTES)
    throw new SwarmError('file_too_large', `file exceeds ${MAX_FILE_BYTES} decoded bytes.`);
  return Buffer.from(data, 'base64');
}

/** Bounded wait for one confined child; timeout is an ordinary bridge failure. */
const CONFINED_WRITE_TIMEOUT_MS = 15_000;
/** Child stderr protocol budget; larger output cannot be a valid error object. */
const MAX_CONFINED_WRITE_ERROR_BYTES = 64 * 1024;
/** Concurrent confined writers; each one is a short-lived process. */
const MAX_CONFINED_WRITES = 4;

/**
 * Path of the write child next to this module. Compiled builds ship `.js`
 * (tests run under Node); `bun run src/...` executes TypeScript directly.
 */
function confinedWriteChildPath(): string {
  const compiled = fileURLToPath(new URL('./confined-write-child.js', import.meta.url));
  if (existsSync(compiled)) return compiled;
  return fileURLToPath(new URL('./confined-write-child.ts', import.meta.url));
}

let activeConfinedWrites = 0;
const waitingConfinedWrites: Array<() => void> = [];

async function acquireConfinedWriteSlot(): Promise<void> {
  if (activeConfinedWrites < MAX_CONFINED_WRITES) {
    activeConfinedWrites += 1;
    return;
  }
  // The releasing writer hands its slot over instead of decrementing first.
  await new Promise<void>((resolve) => waitingConfinedWrites.push(resolve));
}

function releaseConfinedWriteSlot(): void {
  const next = waitingConfinedWrites.shift();
  if (next !== undefined) next();
  else activeConfinedWrites -= 1;
}

/** Map the child's failure protocol; anything unrecognized is a bridge error. */
function confinedWriteFailure(raw: Buffer, code: number | null, signal: NodeJS.Signals | null): Error {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw.toString('utf8'));
  } catch {
    parsed = undefined;
  }
  const record = parsed as { code?: unknown; message?: unknown } | undefined;
  const message = typeof record?.message === 'string' && record.message.length > 0 ? record.message : undefined;
  if (record?.code === 'file_conflict')
    return new SwarmError('file_conflict', message ?? 'workspace layout changed while writing.');
  if (record?.code === 'invalid_file_path')
    return new SwarmError('invalid_file_path', message ?? 'path is not a valid workspace path.');
  return new Error(message ?? `confined workspace write failed (exit ${code ?? signal ?? 'unknown'}).`);
}

/**
 * Run one confined write in a dedicated process.
 *
 * The parent never touches the filesystem path itself: it only validates the
 * request and streams bytes, so a racing symlink cannot redirect the HTTP
 * process' writes. Exit code 0 is the only success signal.
 */
function runConfinedWrite(anchor: string, components: readonly string[], bytes: Buffer): Promise<void> {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [confinedWriteChildPath(), anchor, ...components], {
      stdio: ['pipe', 'ignore', 'pipe'],
    });
    const chunks: Buffer[] = [];
    let collected = 0;
    let settled = false;
    const finish = (error?: Error): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (error === undefined) resolve();
      else reject(error);
    };
    const timer = setTimeout(() => {
      child.kill('SIGKILL');
      finish(new Error('confined workspace write timed out.'));
    }, CONFINED_WRITE_TIMEOUT_MS);
    child.stderr?.on('data', (chunk: Buffer) => {
      if (collected >= MAX_CONFINED_WRITE_ERROR_BYTES) return;
      const accepted = chunk.subarray(0, MAX_CONFINED_WRITE_ERROR_BYTES - collected);
      chunks.push(accepted);
      collected += accepted.length;
    });
    child.on('error', (error) => {
      finish(new Error('cannot start the confined workspace write.', { cause: error }));
    });
    // EPIPE surfaces through `close`; the exit code is authoritative.
    child.stdin?.on('error', () => undefined);
    child.on('close', (code, signal) => {
      if (code === 0) {
        finish();
        return;
      }
      finish(confinedWriteFailure(Buffer.concat(chunks), code, signal));
    });
    child.stdin?.end(bytes);
  });
}

async function writeConfinedFile(anchor: string, components: readonly string[], bytes: Buffer): Promise<void> {
  await acquireConfinedWriteSlot();
  try {
    await runConfinedWrite(anchor, components, bytes);
  } finally {
    releaseConfinedWriteSlot();
  }
}

export async function writeWorkspaceFile(
  manager: SwarmManager,
  logicalEnvId: string,
  path: string,
  data: string,
): Promise<WorkspaceFileEntry> {
  const { sandboxId } = managedWorkspace(manager, logicalEnvId);
  const segments = validateWorkspacePath(path);
  const bytes = decodeFileData(data);
  await writeConfinedFile(manager.root, [sandboxId, 'workspace', ...segments], bytes);
  return { path: logicalPath(segments), sizeBytes: bytes.length };
}

export function parseFileOrder(value: string | null): FileOrder {
  if (value === null) return 'desc';
  if (value === 'asc' || value === 'desc') return value;
  throw new SwarmError('invalid_request', 'order must be asc or desc.');
}

export function parseFileLimit(value: string | null): number {
  if (value === null) return DEFAULT_LIST_LIMIT;
  if (!/^\d+$/.test(value))
    throw new SwarmError('invalid_request', `limit must be an integer between 1 and ${MAX_LIST_LIMIT}.`);
  const limit = Number(value);
  if (!Number.isSafeInteger(limit) || limit < 1 || limit > MAX_LIST_LIMIT)
    throw new SwarmError('invalid_request', `limit must be an integer between 1 and ${MAX_LIST_LIMIT}.`);
  return limit;
}

export function encodeCursor(order: FileOrder, path: string): string {
  return Buffer.from(JSON.stringify({ v: 1, o: order, a: path }), 'utf8').toString('base64url');
}

function invalidCursor(): never {
  throw new SwarmError('invalid_request', 'page must be a cursor returned by a previous list.');
}

export function decodeCursor(value: string, order: FileOrder): FileCursor {
  if (!BASE64URL.test(value)) invalidCursor();
  let text: string;
  try {
    text = Buffer.from(value, 'base64url').toString('utf8');
  } catch {
    invalidCursor();
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    invalidCursor();
  }
  if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) invalidCursor();
  const record = parsed as Record<string, unknown>;
  if (record.v !== 1 || record.o !== order || typeof record.a !== 'string') invalidCursor();
  try {
    validateWorkspacePath(record.a);
  } catch {
    invalidCursor();
  }
  return { version: 1, order, path: record.a };
}

/** Case-sensitive comparison of path components, matching the official ordering. */
function compareSegments(left: readonly string[], right: readonly string[]): number {
  const shared = Math.min(left.length, right.length);
  for (let index = 0; index < shared; index += 1) {
    const a = left[index] as string;
    const b = right[index] as string;
    if (a === b) continue;
    return a < b ? -1 : 1;
  }
  return left.length - right.length;
}

interface ScanEntry {
  readonly segments: readonly string[];
  readonly sizeBytes: number;
}

function emptyPage(): WorkspaceFilePage {
  return { data: [], hasMore: false, next: null };
}

/**
 * `lstat` one path as a best-effort snapshot.
 *
 * `throwIfNoEntry: false` only covers a missing leaf: an ancestor replaced by a
 * non-directory surfaces as `ENOTDIR`, and a stale remote handle as `ESTALE`.
 * Both mean the entry is gone from this scan's point of view and are reported
 * as `undefined`, the same way `readDirectory` treats a vanished directory.
 * Other errors stay ordinary errors (HTTP 500).
 */
function lstatOrUndefined(path: string): Stats | undefined {
  try {
    return lstatSync(path, { throwIfNoEntry: false });
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code;
    if (code === 'ENOENT' || code === 'ENOTDIR' || code === 'ESTALE') return undefined;
    throw new Error('cannot inspect the workspace entry', { cause: error });
  }
}

/**
 * Read one directory as a best-effort snapshot.
 *
 * A directory removed or replaced between the parent's `lstat` and this read
 * is a normal concurrent mutation, not a bridge failure: `ENOENT`, `ENOTDIR`
 * and `ESTALE` yield no entries. Other errors stay ordinary errors (HTTP 500).
 */
function readDirectory(path: string): Dirent[] {
  try {
    return readdirSync(path, { withFileTypes: true });
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code;
    if (code === 'ENOENT' || code === 'ENOTDIR' || code === 'ESTALE') return [];
    throw new Error('cannot read the workspace directory', { cause: error });
  }
}

/** Test-only observation point; the HTTP server never passes hooks. */
export interface ListWorkspaceFilesHooks {
  /** Called before each directory read with its physical absolute path. */
  readonly beforeRead?: (absolute: string) => void;
}

/**
 * Collect regular files below `directory` as a best-effort snapshot.
 *
 * An entry or directory that disappears while the scan runs — deleted, or
 * replaced by a non-directory so that its descendants no longer resolve — is
 * skipped and contributes nothing. Errors that are not concurrent
 * disappearance still fail the page.
 */
function scanWorkspace(directory: string, prefix: readonly string[], hooks: ListWorkspaceFilesHooks): ScanEntry[] {
  const entries: ScanEntry[] = [];
  let visited = 0;
  const walk = (absolute: string, relative: readonly string[]): void => {
    hooks.beforeRead?.(absolute);
    for (const child of readDirectory(absolute)) {
      visited += 1;
      if (visited > MAX_LIST_ENTRIES)
        throw new SwarmError('file_too_large', `list visits more than ${MAX_LIST_ENTRIES} entries (operation: list).`);
      const childPath = join(absolute, child.name);
      const stats = lstatOrUndefined(childPath);
      // Symlinks are neither returned nor followed; other special files and
      // entries that vanished mid-scan are skipped.
      if (stats === undefined || stats.isSymbolicLink()) continue;
      const segments = [...relative, child.name];
      if (stats.isDirectory()) {
        walk(childPath, segments);
        continue;
      }
      if (stats.isFile()) entries.push({ segments, sizeBytes: stats.size });
    }
  };
  walk(directory, prefix);
  return entries;
}

/**
 * List regular files below one logical directory.
 *
 * Entries are sorted by case-sensitive path components, filtered by the
 * exclusive keyset cursor of the previous page and sliced to `limit`. Symlinks
 * never appear. A missing filter directory is an empty page; a symlink or a
 * non-directory filter is `400 invalid_file_path`.
 *
 * The scan is a best-effort snapshot, not a linearizable view: entries and
 * directories that disappear while the scan runs — including a parent that was
 * replaced by a non-directory — contribute nothing instead of failing the page.
 * The same holds for the roots and the filter walk: a path that vanished on the
 * way to it is an empty page, while a path that still resolves to a symlink or
 * a non-directory keeps the existing conflict/`400` answer. A symlink is
 * skipped based on the `lstat` taken during the scan.
 */
export function listWorkspaceFiles(
  workspaceRoot: string,
  options: ListWorkspaceFilesOptions,
  hooks: ListWorkspaceFilesHooks = {},
): WorkspaceFilePage {
  if (!Number.isSafeInteger(options.limit) || options.limit < 1 || options.limit > MAX_LIST_LIMIT)
    throw new SwarmError('invalid_request', `limit must be an integer between 1 and ${MAX_LIST_LIMIT}.`);
  if (options.after !== null && options.after.order !== options.order)
    throw new SwarmError('invalid_request', 'page does not match the requested order.');
  const filter = validateWorkspacePath(options.dir, { allowRoot: true });

  const sandboxRoot = dirname(workspaceRoot);
  const sandboxEntry = lstatOrUndefined(sandboxRoot);
  if (sandboxEntry === undefined) return emptyPage();
  if (sandboxEntry.isSymbolicLink() || !sandboxEntry.isDirectory()) layoutConflict();
  const rootEntry = lstatOrUndefined(workspaceRoot);
  if (rootEntry === undefined) return emptyPage();
  if (rootEntry.isSymbolicLink() || !rootEntry.isDirectory()) layoutConflict();

  let directory = workspaceRoot;
  for (const segment of filter) {
    directory = join(directory, segment);
    const entry = lstatOrUndefined(directory);
    if (entry === undefined) return emptyPage();
    if (entry.isSymbolicLink() || !entry.isDirectory())
      throw new SwarmError('invalid_file_path', 'path must be a directory inside /workspace.');
  }

  const entries = scanWorkspace(directory, filter, hooks);
  entries.sort((left, right) => {
    const comparison = compareSegments(left.segments, right.segments);
    return options.order === 'asc' ? comparison : -comparison;
  });

  let windowEntries = entries;
  if (options.after !== null) {
    const after = validateWorkspacePath(options.after.path);
    windowEntries = entries.filter((entry) => {
      const comparison = compareSegments(entry.segments, after);
      return options.order === 'asc' ? comparison > 0 : comparison < 0;
    });
  }

  const pageEntries = windowEntries.slice(0, options.limit);
  const hasMore = windowEntries.length > pageEntries.length;
  const last = pageEntries[pageEntries.length - 1];
  return {
    data: pageEntries.map((entry) => ({ path: logicalPath(entry.segments), sizeBytes: entry.sizeBytes })),
    hasMore,
    next: hasMore && last !== undefined ? encodeCursor(options.order, logicalPath(last.segments)) : null,
  };
}
