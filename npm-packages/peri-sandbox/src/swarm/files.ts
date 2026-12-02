import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { basename, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { sandboxIdPattern } from '../instance/options.js';
import { MAX_WORKSPACE_SEGMENTS } from './confined-path.js';
import {
  type ConfinedReadEntry,
  type ConfinedReadHooks,
  type ConfinedReadResult,
  readConfined,
} from './confined-read.js';
import { SwarmError } from './errors.js';
import type { SwarmManager } from './manager.js';

/**
 * Decoded-bytes ceiling of the bridge. The gateway rejects above 4 MiB first;
 * this is the second gate and the one the bridge itself promises.
 */
export const MAX_FILE_BYTES = 8 * 1024 * 1024;
/**
 * Raw HTTP request-body ceiling of the bridge.
 *
 * 8 MiB of decoded data is ~10.7 MiB of base64 plus the JSON envelope, so 12
 * MiB admits every file the bridge accepts and rejects the rest before it is
 * buffered: `Bun.serve` refuses larger bodies and `createFile` refuses a larger
 * declared `content-length` without reading a chunk.
 */
export const MAX_FILE_REQUEST_BYTES = 12 * 1024 * 1024;
/** Directory entries one list call may visit; exceeding it is `413 file_too_large`. */
export const MAX_LIST_ENTRIES = 50_000;
export const MAX_WORKSPACE_PATH_LENGTH = 4096;
export { MAX_WORKSPACE_SEGMENTS };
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
 * Longest key `logicalPath` can emit: `/workspace` plus one `/<name>` per
 * component. A name is bounded by NAME_MAX (255), so each component accounts
 * for 256 characters including its separator; the separator after the root is
 * part of the first component's budget. That is 10 + 128 × 256 = 32,778.
 */
const MAX_LISTING_KEY_LENGTH = WORKSPACE_ROOT.length + MAX_WORKSPACE_SEGMENTS * 256;

function invalidListingKey(): never {
  throw new SwarmError('invalid_request', 'page must be a cursor returned by a previous list.');
}

/**
 * Validate one cursor/listing key and return its components.
 *
 * A listing key only takes part in ordering comparisons; it never reaches the
 * filesystem. The write-path rules for reserved first components, backslashes
 * and `/workspace/outputs` therefore do not apply: a file below `.codex` is
 * still listed and must be usable as a cursor. Only the shape that
 * `logicalPath` can produce is required.
 */
export function validateListingKey(path: string): readonly string[] {
  if (path.length === 0 || path.length > MAX_LISTING_KEY_LENGTH) invalidListingKey();
  if (path.includes('\0') || !path.startsWith(`${WORKSPACE_ROOT}/`)) invalidListingKey();
  const segments = path.split('/').slice(2);
  if (segments.length === 0 || segments.length > MAX_WORKSPACE_SEGMENTS) invalidListingKey();
  if (segments.some((segment) => segment === '' || segment === '.' || segment === '..')) invalidListingKey();
  return segments;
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
  manager.verifySeedWorkspace(logicalEnvId);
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

/** Bounded wait for one confined child; a timeout is a 503 with an unknown outcome. */
const CONFINED_WRITE_TIMEOUT_MS = 15_000;
/**
 * Wait for a killed child to be reaped before giving up on `close`.
 *
 * `close` follows every signal sent to a live child, so this only covers a
 * child the kernel cannot reap: without it the request would hang while the
 * write barrier stayed held even though the write already failed.
 */
const CONFINED_WRITE_REAP_TIMEOUT_MS = 1_000;
/** Child stderr protocol budget; larger output cannot be a valid error object. */
const MAX_CONFINED_WRITE_ERROR_BYTES = 64 * 1024;
/** Concurrent confined writers; each one is a short-lived process. */
const MAX_CONFINED_WRITES = 4;
/** Write requests admitted at once, counting active and waiting requests. */
const MAX_PENDING_WRITE_REQUESTS = 64;
/** Request bytes declared by admitted writes, counting active and waiting ones. */
const MAX_PENDING_WRITE_BYTES = 64 * 1024 * 1024;
/** Writes one logical target may hold, counting the active and the waiting ones. */
const MAX_PENDING_WRITES_PER_TARGET = 8;

/** Lease on the write-admission budget; `release` is idempotent. */
export interface WriteAdmission {
  release(): void;
}

let pendingWriteRequests = 0;
let pendingWriteBytes = 0;

/** Unknown or invalid sizes are charged the full request ceiling, never less. */
function billedBytes(declaredBytes: number | undefined): number {
  if (declaredBytes === undefined || !Number.isSafeInteger(declaredBytes) || declaredBytes < 0)
    return MAX_FILE_REQUEST_BYTES;
  return declaredBytes;
}

/**
 * Reserve one slot for a write request before its body is decoded.
 *
 * The bound covers active and waiting requests: `createFile` holds the lease
 * across `request.json()` and the committed write, so at most 64 request bodies
 * are buffered at once whatever the connection count. The position is taken
 * synchronously, so a burst of POSTs cannot observe a stale count.
 */
export function admitWorkspaceWrite(declaredBytes?: number): WriteAdmission {
  const bytes = billedBytes(declaredBytes);
  if (pendingWriteRequests >= MAX_PENDING_WRITE_REQUESTS || pendingWriteBytes + bytes > MAX_PENDING_WRITE_BYTES)
    throw new SwarmError('write_queue_full', 'too many workspace writes are pending; retry later.');
  pendingWriteRequests += 1;
  pendingWriteBytes += bytes;
  let released = false;
  return {
    release: () => {
      if (released) return;
      released = true;
      pendingWriteRequests -= 1;
      pendingWriteBytes -= bytes;
    },
  };
}

interface TargetQueue {
  /** Writers holding or waiting for this target. */
  pending: number;
  /** Resolves when the current holder releases the target. */
  tail: Promise<void>;
}

const targetQueues = new Map<string, TargetQueue>();

/**
 * Run `task` after every earlier write to the same target finished.
 *
 * `rename` alone keeps concurrent writers consistent (the last rename wins),
 * but the post-commit recheck of an earlier writer must not observe a later
 * writer's commit and then unlink it. The FIFO chain gives every write —
 * including its rollback — a settled target to inspect, and bounds how many
 * requests one hot target can hold. The key is the exact logical target, so
 * distinct paths never wait for each other.
 */
async function withTargetWriteLock<T>(key: string, task: () => Promise<T>): Promise<T> {
  let queue = targetQueues.get(key);
  if (queue === undefined) {
    queue = { pending: 0, tail: Promise.resolve() };
    targetQueues.set(key, queue);
  } else if (queue.pending >= MAX_PENDING_WRITES_PER_TARGET) {
    throw new SwarmError('write_queue_full', 'too many writes are pending for this path; retry later.');
  }
  const entry = queue;
  entry.pending += 1;
  const previous = entry.tail;
  let open: () => void = () => undefined;
  entry.tail = new Promise<void>((resolve) => {
    open = resolve;
  });
  await previous;
  try {
    return await task();
  } finally {
    open();
    entry.pending -= 1;
    // Identity, not the key alone: a queue created after this one drained must
    // not be dropped by the writer that just finished.
    if (entry.pending === 0 && targetQueues.get(key) === entry) targetQueues.delete(key);
  }
}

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
 *
 * A timeout kills the child at an arbitrary point relative to its commit, so
 * the outcome is unknown rather than failed: the file may have been committed,
 * and the caller must list the workspace before retrying instead of assuming
 * nothing was written.
 *
 * The rejection is raised only after the killed child was reaped, never when
 * the signal was sent: the caller releases the confined-write slot and the
 * deletion barrier when this promise settles, and a child that has not been
 * reaped could still issue its own `mkdir`/`rename` afterwards and re-create a
 * workspace the caller already deleted. Waiting for `close` makes "the write is
 * over" and "the process is gone" the same instant.
 */
function runConfinedWrite(
  anchor: string,
  components: readonly string[],
  bytes: Buffer,
  timeoutMs = CONFINED_WRITE_TIMEOUT_MS,
): Promise<void> {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [confinedWriteChildPath(), anchor, ...components], {
      stdio: ['pipe', 'ignore', 'pipe'],
    });
    const chunks: Buffer[] = [];
    let collected = 0;
    let settled = false;
    /** Set once the deadline passed; the exit status is then no longer reliable. */
    let timedOut = false;
    let reapTimer: NodeJS.Timeout | undefined;
    const unknownOutcome = (): SwarmError =>
      new SwarmError('write_outcome_unknown', 'confined workspace write timed out; the file may have been committed.');
    const finish = (error?: Error): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (reapTimer !== undefined) clearTimeout(reapTimer);
      if (error === undefined) resolve();
      else reject(error);
    };
    const timer = setTimeout(() => {
      timedOut = true;
      // `kill` only queues the signal; `close` below decides when the outcome is
      // reported, i.e. once the process is gone.
      child.kill('SIGKILL');
      reapTimer = setTimeout(() => finish(unknownOutcome()), CONFINED_WRITE_REAP_TIMEOUT_MS);
      // The child itself keeps the loop alive; this timer must not.
      reapTimer.unref();
    }, timeoutMs);
    child.stderr?.on('data', (chunk: Buffer) => {
      if (collected >= MAX_CONFINED_WRITE_ERROR_BYTES) return;
      const accepted = chunk.subarray(0, MAX_CONFINED_WRITE_ERROR_BYTES - collected);
      chunks.push(accepted);
      collected += accepted.length;
    });
    child.on('error', (error) => {
      // A spawn that failed never ran the child, so nothing can be committed and
      // the cause is still authoritative. After a timeout the error can come
      // from the kill itself; `close` is the one that settles.
      if (timedOut) return;
      finish(new Error('cannot start the confined workspace write.', { cause: error }));
    });
    // EPIPE surfaces through `close`; the exit code is authoritative.
    child.stdin?.on('error', () => undefined);
    child.on('close', (code, signal) => {
      // A child killed by the timeout may have committed before the signal was
      // handled, whatever status it reports and whatever it wrote to stderr.
      if (timedOut) {
        finish(unknownOutcome());
        return;
      }
      if (code === 0) {
        finish();
        return;
      }
      finish(confinedWriteFailure(Buffer.concat(chunks), code, signal));
    });
    child.stdin?.end(bytes);
  });
}

async function writeConfinedFile(
  anchor: string,
  components: readonly string[],
  bytes: Buffer,
  timeoutMs?: number,
): Promise<void> {
  await acquireConfinedWriteSlot();
  try {
    await runConfinedWrite(anchor, components, bytes, timeoutMs);
  } finally {
    releaseConfinedWriteSlot();
  }
}

/** 冷态 seed 的独占 staging 不经过对外路由；复用同一受限子进程、权限和并发预算。 */
export async function writeStagedSeedFile(
  anchor: string,
  components: readonly string[],
  bytes: Buffer,
  deadline: number,
): Promise<void> {
  await acquireConfinedWriteSlot();
  try {
    const remaining = deadline - performance.now();
    if (remaining <= 0) throw new SwarmError('seed_unavailable', 'sandbox seed deadline exceeded.');
    await runConfinedWrite(anchor, components, bytes, Math.min(remaining, CONFINED_WRITE_TIMEOUT_MS));
  } finally {
    releaseConfinedWriteSlot();
  }
}

/** Test-only observation points; production callers pass no hooks. */
export interface WorkspaceWriteHooks {
  /** After the barrier lease and the target lock, before the child spawns. */
  beforeSpawn?: () => Promise<void>;
}

export interface WriteWorkspaceFileOptions {
  /** Lease from `admitWorkspaceWrite`; the caller keeps ownership of it. */
  readonly admission?: WriteAdmission;
  /** Test-only override of the confined child timeout. */
  readonly timeoutMs?: number;
  /** Test-only observation points; the HTTP route passes none. */
  readonly hooks?: WorkspaceWriteHooks;
}

/**
 * Write one file below `/workspace`.
 *
 * Path and base64 validation run first (pure, no I/O). The write then holds a
 * deletion barrier for the whole confined child, re-checks the managed binding
 * under that barrier, and serializes with other writes to the same logical
 * target. The order is what makes the two outcomes final: a delete that started
 * first surfaces as `sandbox_not_found`, a delete that started second waits and
 * then removes the directory — neither can be followed by a re-created
 * workspace.
 *
 * A timed-out write fails as `write_outcome_unknown`, because the file may
 * already be committed. The barrier and the child slot are still held until
 * the killed child has been reaped, so a delete that starts after the failed
 * write cannot race a still-running `mkdir`/`rename` from that child.
 */
export async function writeWorkspaceFile(
  manager: SwarmManager,
  logicalEnvId: string,
  path: string,
  data: string,
  options: WriteWorkspaceFileOptions = {},
): Promise<WorkspaceFileEntry> {
  const segments = validateWorkspacePath(path);
  const bytes = decodeFileData(data);
  const ownsAdmission = options.admission === undefined;
  const admission = options.admission ?? admitWorkspaceWrite(bytes.length);
  try {
    const release = await manager.acquireWorkspaceWrite(logicalEnvId);
    try {
      // Re-read the binding under the barrier: a delete that won the race must
      // be reported instead of resurrecting the workspace directory.
      const { sandboxId } = managedWorkspace(manager, logicalEnvId);
      const key = `${sandboxId}\u0000${logicalPath(segments)}`;
      await withTargetWriteLock(key, async () => {
        await options.hooks?.beforeSpawn?.();
        await writeConfinedFile(manager.root, [sandboxId, 'workspace', ...segments], bytes, options.timeoutMs);
      });
      return { path: logicalPath(segments), sizeBytes: bytes.length };
    } finally {
      release();
    }
  } finally {
    if (ownsAdmission) admission.release();
  }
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
    validateListingKey(record.a);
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

/** Bounded wait for one confined read; a timeout is an ordinary bridge failure. */
const LIST_CHILD_TIMEOUT_MS = 30_000;
/** Child stdout budget; a full page of 50k entries stays far below it. */
const LIST_CHILD_MAX_OUTPUT_BYTES = 64 * 1024 * 1024;
/** Child stderr kept for the internal error message only. */
const MAX_LIST_CHILD_ERROR_BYTES = 64 * 1024;

/**
 * Path of the read child next to this module. Compiled builds ship `.js`
 * (tests run under Node); `bun run src/...` executes TypeScript directly.
 */
function confinedReadChildPath(): string {
  const compiled = fileURLToPath(new URL('./confined-read-child.js', import.meta.url));
  if (existsSync(compiled)) return compiled;
  return fileURLToPath(new URL('./confined-read-child.ts', import.meta.url));
}

interface ConfinedReadRequest {
  readonly anchor: string;
  readonly sandboxId: string;
  readonly filter: readonly string[];
  readonly maxEntries: number;
}

function isPlainListingSegment(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    value.length > 0 &&
    value !== '.' &&
    value !== '..' &&
    !value.includes('/') &&
    !value.includes('\0')
  );
}

/**
 * Validate one read result. A malformed payload is a bridge failure, never a
 * partial page: entries that cannot be verified are not served.
 */
function normalizeReadResult(value: unknown): ConfinedReadResult {
  if (value === null || typeof value !== 'object') throw new Error('confined workspace read returned no result.');
  const record = value as { status?: unknown; entries?: unknown; visited?: unknown };
  if (record.status === 'missing') return { status: 'missing' };
  if (record.status !== 'ok' || !Array.isArray(record.entries))
    throw new Error('confined workspace read returned an invalid result.');
  const { visited } = record;
  if (typeof visited !== 'number' || !Number.isSafeInteger(visited) || visited < 0 || visited > MAX_LIST_ENTRIES)
    throw new Error('confined workspace read returned an invalid entry budget.');
  const entries = record.entries.map((entry: unknown): ConfinedReadEntry => {
    if (entry === null || typeof entry !== 'object' || Array.isArray(entry))
      throw new Error('confined workspace read returned an invalid entry.');
    const { segments, sizeBytes } = entry as { segments?: unknown; sizeBytes?: unknown };
    if (!Array.isArray(segments) || segments.length === 0 || segments.length > MAX_WORKSPACE_SEGMENTS)
      throw new Error('confined workspace read returned an invalid entry path.');
    const names: string[] = [];
    for (const segment of segments) {
      if (!isPlainListingSegment(segment)) throw new Error('confined workspace read returned an invalid entry path.');
      names.push(segment);
    }
    if (typeof sizeBytes !== 'number' || !Number.isSafeInteger(sizeBytes) || sizeBytes < 0)
      throw new Error('confined workspace read returned an invalid entry size.');
    return { segments: names, sizeBytes };
  });
  return { status: 'ok', entries, visited };
}

/** Map one child protocol failure; anything unrecognized is a bridge error. */
function confinedReadFailure(value: unknown): Error {
  const record = value as { code?: unknown; message?: unknown } | null;
  const message = typeof record?.message === 'string' && record.message.length > 0 ? record.message : undefined;
  if (record?.code === 'file_conflict')
    return new SwarmError('file_conflict', message ?? 'workspace layout changed while reading.');
  if (record?.code === 'invalid_file_path')
    return new SwarmError('invalid_file_path', message ?? 'path is not a valid workspace path.');
  if (record?.code === 'file_too_large')
    return new SwarmError(
      'file_too_large',
      message ?? `list visits more than ${MAX_LIST_ENTRIES} entries (operation: list).`,
    );
  return new Error(message ?? 'confined workspace read failed.');
}

/**
 * Run one confined read in a dedicated process.
 *
 * The parent never chdirs and never resolves a workspace name itself: it only
 * validates the request and reads the child's JSON page. A non-zero exit, an
 * oversized or malformed payload, or a timeout is an ordinary bridge failure
 * (HTTP 500), never a partial page.
 */
function runConfinedRead(request: ConfinedReadRequest): Promise<ConfinedReadResult> {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [confinedReadChildPath()], {
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    const stdout: Buffer[] = [];
    const stderr: Buffer[] = [];
    let outputBytes = 0;
    let errorBytes = 0;
    let settled = false;
    const finish = (error?: Error, result?: ConfinedReadResult): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (error !== undefined) reject(error);
      else if (result !== undefined) resolve(result);
      else reject(new Error('confined workspace read produced no result.'));
    };
    const timer = setTimeout(() => {
      child.kill('SIGKILL');
      finish(new Error('confined workspace read timed out.'));
    }, LIST_CHILD_TIMEOUT_MS);
    child.stdout?.on('data', (chunk: Buffer) => {
      if (settled) return;
      outputBytes += chunk.length;
      if (outputBytes > LIST_CHILD_MAX_OUTPUT_BYTES) {
        child.kill('SIGKILL');
        finish(new Error('confined workspace read produced too much output.'));
        return;
      }
      stdout.push(chunk);
    });
    child.stderr?.on('data', (chunk: Buffer) => {
      if (errorBytes >= MAX_LIST_CHILD_ERROR_BYTES) return;
      const accepted = chunk.subarray(0, MAX_LIST_CHILD_ERROR_BYTES - errorBytes);
      stderr.push(accepted);
      errorBytes += accepted.length;
    });
    child.on('error', (error) => {
      finish(new Error('cannot start the confined workspace read.', { cause: error }));
    });
    // EPIPE surfaces through `close`; the exit code is authoritative.
    child.stdin?.on('error', () => undefined);
    child.on('close', (code, signal) => {
      if (settled) return;
      if (code !== 0) {
        const detail = Buffer.concat(stderr).toString('utf8');
        finish(
          new Error(
            `confined workspace read failed (exit ${code ?? signal ?? 'unknown'})${detail.length > 0 ? `: ${detail}` : '.'}`,
          ),
        );
        return;
      }
      let parsed: unknown;
      try {
        parsed = JSON.parse(Buffer.concat(stdout).toString('utf8'));
      } catch (error) {
        finish(new Error('confined workspace read returned malformed output.', { cause: error }));
        return;
      }
      const record = parsed as { status?: unknown } | null;
      if (record?.status === 'error') {
        finish(confinedReadFailure(record));
        return;
      }
      try {
        finish(undefined, normalizeReadResult(parsed));
      } catch (error) {
        finish(error instanceof Error ? error : new Error('confined workspace read returned an invalid result.'));
      }
    });
    child.stdin?.end(JSON.stringify(request));
  });
}

function assertPageOptions(options: ListWorkspaceFilesOptions): void {
  if (!Number.isSafeInteger(options.limit) || options.limit < 1 || options.limit > MAX_LIST_LIMIT)
    throw new SwarmError('invalid_request', `limit must be an integer between 1 and ${MAX_LIST_LIMIT}.`);
  if (options.after !== null && options.after.order !== options.order)
    throw new SwarmError('invalid_request', 'page does not match the requested order.');
}

function confinedReadRequest(workspaceRoot: string, filter: readonly string[]): ConfinedReadRequest {
  const sandboxRoot = dirname(workspaceRoot);
  return {
    anchor: dirname(sandboxRoot),
    sandboxId: basename(sandboxRoot),
    filter,
    maxEntries: MAX_LIST_ENTRIES,
  };
}

/** Sort, apply the exclusive keyset cursor and slice one scanned page. */
function pageFromEntries(entries: readonly ScanEntry[], options: ListWorkspaceFilesOptions): WorkspaceFilePage {
  const sorted = [...entries].sort((left, right) => {
    const comparison = compareSegments(left.segments, right.segments);
    return options.order === 'asc' ? comparison : -comparison;
  });

  let windowEntries = sorted;
  if (options.after !== null) {
    const after = validateListingKey(options.after.path);
    windowEntries = sorted.filter((entry) => {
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

function pageFromReadResult(result: ConfinedReadResult, options: ListWorkspaceFilesOptions): WorkspaceFilePage {
  if (result.status === 'missing') return emptyPage();
  const entries: ScanEntry[] = result.entries.map((entry) => ({
    segments: entry.segments,
    sizeBytes: entry.sizeBytes,
  }));
  return pageFromEntries(entries, options);
}

/**
 * List regular files below one logical directory.
 *
 * Entries are sorted by case-sensitive path components, filtered by the
 * exclusive keyset cursor of the previous page and sliced to `limit`. Symlinks
 * never appear. A missing layout or filter directory is an empty page; a symlink
 * or a non-directory layout is `409 file_conflict`, and the same shape in the
 * filter is `400 invalid_file_path`.
 *
 * The walk itself runs in a dedicated process anchored at the manager root, so
 * a parent replaced by a symlink during the scan cannot redirect it. The scan is
 * still a best-effort snapshot: entries and directories that disappear while it
 * runs contribute nothing instead of failing the page.
 */
export async function listWorkspaceFiles(
  workspaceRoot: string,
  options: ListWorkspaceFilesOptions,
): Promise<WorkspaceFilePage> {
  assertPageOptions(options);
  const filter = validateWorkspacePath(options.dir, { allowRoot: true });
  const result = normalizeReadResult(await runConfinedRead(confinedReadRequest(workspaceRoot, filter)));
  return pageFromReadResult(result, options);
}

/**
 * Synchronous in-process read path used by deterministic race tests only.
 *
 * Production handlers call `listWorkspaceFiles`, which keeps `chdir` in a
 * dedicated child. This entry changes the process cwd and restores it before
 * returning, including when a hook or a traversal check throws.
 */
export function listWorkspaceFilesInProcess(
  workspaceRoot: string,
  options: ListWorkspaceFilesOptions,
  hooks: ConfinedReadHooks = {},
): WorkspaceFilePage {
  assertPageOptions(options);
  const filter = validateWorkspacePath(options.dir, { allowRoot: true });
  const result = normalizeReadResult(readConfined({ ...confinedReadRequest(workspaceRoot, filter), hooks }));
  return pageFromReadResult(result, options);
}
