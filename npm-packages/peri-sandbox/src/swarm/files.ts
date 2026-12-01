import { randomBytes } from 'node:crypto';
import {
  closeSync,
  type Dirent,
  fsyncSync,
  lstatSync,
  mkdirSync,
  openSync,
  readdirSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { basename, dirname, join } from 'node:path';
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

/**
 * Validate a logical workspace path and return its relative components.
 *
 * Mirrors the official SDK `validateAgentFilePath` rules (starting slash,
 * no backslash/NUL, no empty/`.`/`..` component, reserved first component,
 * no `/workspace/outputs`) plus the bridge's length and component budgets.
 * `allowRoot` admits exactly `/workspace` for list requests.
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
  const first = segments[0] ?? '';
  if (first === '.codex' || first === '.managed-agents' || first.startsWith('.managed-agents-')) invalidPath();
  if (path === `${WORKSPACE_ROOT}/outputs`) invalidPath();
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
 * file API outside the managed root.
 */
export function resolveWorkspace(manager: SwarmManager, logicalEnvId: string): string {
  const description = manager.describe(logicalEnvId);
  if (description === undefined) throw new SwarmError('sandbox_not_found', 'sandbox is not running.');
  const expected = join(manager.root, description.sandboxId, 'workspace');
  if (description.workspacePath !== expected)
    throw new SwarmError('file_conflict', 'workspace layout is not managed by this bridge.');
  return expected;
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

function ensureRealDirectory(path: string): void {
  const entry = lstatSync(path, { throwIfNoEntry: false });
  if (entry === undefined) {
    try {
      // The parent is an already verified managed directory, so one level is enough.
      mkdirSync(path, { mode: 0o700 });
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'EEXIST')
        throw new Error('cannot prepare the workspace directory', { cause: error });
    }
    const created = lstatSync(path);
    if (created.isSymbolicLink() || !created.isDirectory()) layoutConflict();
    return;
  }
  if (entry.isSymbolicLink() || !entry.isDirectory()) layoutConflict();
}

/** Write through a same-directory temp file so readers never observe a partial file. */
function writeTempAndRename(directory: string, target: string, bytes: Buffer): void {
  const temporary = join(directory, `.${basename(target)}.${process.pid}.${randomBytes(6).toString('hex')}.tmp`);
  let descriptor: number | undefined;
  try {
    descriptor = openSync(temporary, 'wx', 0o600);
    writeFileSync(descriptor, bytes);
    fsyncSync(descriptor);
    closeSync(descriptor);
    descriptor = undefined;
    renameSync(temporary, target);
  } catch (error) {
    if (descriptor !== undefined) {
      try {
        closeSync(descriptor);
      } catch {
        // Closing failure must not mask the primary error.
      }
    }
    try {
      unlinkSync(temporary);
    } catch {
      // The temp file may never have been created or may already be renamed.
    }
    if (error instanceof SwarmError) throw error;
    throw new Error('cannot replace the workspace file', { cause: error });
  }
}

/**
 * Create or replace one regular file below `workspaceRoot`.
 *
 * Every existing path component is checked with `lstat`: a symlink or a
 * non-directory parent is refused instead of followed. Missing directories are
 * created 0700 and re-checked. The target itself is refused when it is not a
 * regular file, even though rename would replace a symlink rather than write
 * through it.
 */
export function writeFileAtomic(workspaceRoot: string, segments: readonly string[], bytes: Buffer): void {
  if (segments.length === 0) invalidPath();
  ensureRealDirectory(dirname(workspaceRoot));
  ensureRealDirectory(workspaceRoot);
  let directory = workspaceRoot;
  for (const segment of segments.slice(0, -1)) {
    directory = join(directory, segment);
    ensureRealDirectory(directory);
  }
  const target = join(directory, segments[segments.length - 1] as string);
  const existing = lstatSync(target, { throwIfNoEntry: false });
  if (existing !== undefined && (existing.isSymbolicLink() || !existing.isFile()))
    throw new SwarmError('file_conflict', 'target exists and is not a regular file.');
  writeTempAndRename(directory, target, bytes);
}

export function writeWorkspaceFile(
  manager: SwarmManager,
  logicalEnvId: string,
  path: string,
  data: string,
): WorkspaceFileEntry {
  const workspaceRoot = resolveWorkspace(manager, logicalEnvId);
  const segments = validateWorkspacePath(path);
  const bytes = decodeFileData(data);
  writeFileAtomic(workspaceRoot, segments, bytes);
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

function readDirectory(path: string): Dirent[] {
  try {
    return readdirSync(path, { withFileTypes: true });
  } catch (error) {
    throw new Error('cannot read the workspace directory', { cause: error });
  }
}

function scanWorkspace(directory: string, prefix: readonly string[]): ScanEntry[] {
  const entries: ScanEntry[] = [];
  let visited = 0;
  const walk = (absolute: string, relative: readonly string[]): void => {
    for (const child of readDirectory(absolute)) {
      visited += 1;
      if (visited > MAX_LIST_ENTRIES)
        throw new SwarmError('file_too_large', `list visits more than ${MAX_LIST_ENTRIES} entries (operation: list).`);
      const childPath = join(absolute, child.name);
      const stats = lstatSync(childPath, { throwIfNoEntry: false });
      // Symlinks are neither returned nor followed; other special files are skipped.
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
 */
export function listWorkspaceFiles(workspaceRoot: string, options: ListWorkspaceFilesOptions): WorkspaceFilePage {
  if (!Number.isSafeInteger(options.limit) || options.limit < 1 || options.limit > MAX_LIST_LIMIT)
    throw new SwarmError('invalid_request', `limit must be an integer between 1 and ${MAX_LIST_LIMIT}.`);
  if (options.after !== null && options.after.order !== options.order)
    throw new SwarmError('invalid_request', 'page does not match the requested order.');
  const filter = validateWorkspacePath(options.dir, { allowRoot: true });

  const sandboxRoot = dirname(workspaceRoot);
  const sandboxEntry = lstatSync(sandboxRoot, { throwIfNoEntry: false });
  if (sandboxEntry === undefined) return emptyPage();
  if (sandboxEntry.isSymbolicLink() || !sandboxEntry.isDirectory()) layoutConflict();
  const rootEntry = lstatSync(workspaceRoot, { throwIfNoEntry: false });
  if (rootEntry === undefined) return emptyPage();
  if (rootEntry.isSymbolicLink() || !rootEntry.isDirectory()) layoutConflict();

  let directory = workspaceRoot;
  for (const segment of filter) {
    directory = join(directory, segment);
    const entry = lstatSync(directory, { throwIfNoEntry: false });
    if (entry === undefined) return emptyPage();
    if (entry.isSymbolicLink() || !entry.isDirectory())
      throw new SwarmError('invalid_file_path', 'path must be a directory inside /workspace.');
  }

  const entries = scanWorkspace(directory, filter);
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
