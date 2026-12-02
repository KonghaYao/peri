import { type BigIntStats, closeSync, type Dirent, lstatSync, openSync, readdirSync, type Stats } from 'node:fs';
import { isAbsolute, join } from 'node:path';
import {
  conflict,
  cwdIdentity,
  DIRECTORY_FLAGS,
  directoryIdentity,
  enterCwd,
  errnoOf,
  type FileIdentity,
  identityOf,
  invalidPath,
  isWorkspaceTempName,
  MAX_WORKSPACE_SEGMENTS,
  sameIdentity,
  systemFailure,
} from './confined-path.js';
import { SwarmError } from './errors.js';

/** Every directory check after entry reads with this message; the text is the wire `message`. */
const CHANGED = 'workspace directory changed while reading.';
const UNMANAGED = 'workspace layout is not a managed directory.';
const NOT_DIRECTORY = 'path must be a directory inside /workspace.';
const NAME_LIMIT = 'a workspace path component exceeds the platform name limit.';
const DEPTH_LIMIT = 'a workspace path exceeds the maximum component budget.';

/** Test-only observation points; the child process entry never accepts hooks. */
export interface ConfinedReadHooks {
  /** Before a directory is opened and read, with its would-be physical absolute path. */
  readonly beforeRead?: (physicalAbsolute: string) => void;
  /** After the directory was opened and pinned, before the name check and `chdir`. */
  readonly afterOpen?: (component: string, depth: number) => void;
  /**
   * Test-only: after the `lstat` identity recheck passed, before `chdir` follows
   * the name. It exists so the window between the recheck and `chdir` can be
   * covered deterministically; the read child protocol never carries hooks.
   */
  readonly beforeEnter?: (component: string, depth: number) => void;
  /** After a directory was fully enumerated, before `chdir('..')` returns to its parent. */
  readonly afterList?: (physicalAbsolute: string) => void;
}

export interface ConfinedReadOptions {
  /** Managed root, expected to be a canonical absolute path. */
  readonly anchor: string;
  /** Relative layout component below the anchor; validated by the parent bridge. */
  readonly sandboxId: string;
  /** `/workspace`-relative filter directory; already validated by the parent bridge. */
  readonly filter: readonly string[];
  /** Entry budget of one list call. */
  readonly maxEntries: number;
  /** Test-only hooks; production passes nothing. */
  readonly hooks?: ConfinedReadHooks;
}

export interface ConfinedReadEntry {
  /** Complete `/workspace`-relative components, including the filter prefix. */
  readonly segments: readonly string[];
  readonly sizeBytes: number;
}

export type ConfinedReadResult =
  | { readonly status: 'ok'; readonly entries: readonly ConfinedReadEntry[]; readonly visited: number }
  | { readonly status: 'missing' };

/** Error semantics of one traversal layer; missing layout/filter is an empty page. */
type Layer = 'layout' | 'filter' | 'scan';

interface EnteredLevel {
  readonly component: string;
  readonly identity: FileIdentity;
  readonly parentIdentity: FileIdentity;
}

interface LevelFrame extends EnteredLevel {
  /** Entry count when this level was entered; a failed post-check discards from here. */
  readonly mark: number;
}

type EnterOutcome =
  | { readonly kind: 'entered'; readonly level: EnteredLevel }
  | { readonly kind: 'missing' }
  | { readonly kind: 'skipped' };

interface ReadCounter {
  visited: number;
}

interface WalkContext {
  readonly entries: ConfinedReadEntry[];
  readonly counter: ReadCounter;
  readonly hooks: ConfinedReadHooks;
  readonly maxEntries: number;
  readonly filterLength: number;
}

function validateAnchor(anchor: string): void {
  if (!isAbsolute(anchor) || anchor.includes('\0')) throw new Error('workspace anchor must be an absolute path.');
}

function validateComponent(component: string): void {
  if (
    component.length === 0 ||
    component === '.' ||
    component === '..' ||
    component.includes('/') ||
    component.includes('\\') ||
    component.includes('\0')
  )
    throw new Error('confined read components must be plain names.');
}

/**
 * `lstat` one entry name relative to the anchored cwd.
 *
 * `throwIfNoEntry: false` only covers a missing leaf: an ancestor replaced by a
 * non-directory surfaces as `ENOTDIR`, and a stale remote handle as `ESTALE`.
 * Both mean the entry is gone from this scan's point of view. Too-long names
 * are the caller's path being unsupported, not a race (HTTP 400).
 */
function entryStats(name: string): Stats | undefined {
  try {
    return lstatSync(name, { throwIfNoEntry: false });
  } catch (error) {
    const code = errnoOf(error);
    if (code === 'ENOENT' || code === 'ENOTDIR' || code === 'ESTALE') return undefined;
    if (code === 'ENAMETOOLONG') invalidPath(NAME_LIMIT);
    systemFailure(error, 'cannot inspect the workspace entry');
  }
}

/** `lstat` one directory name relative to the anchored cwd, for the identity rechecks. */
function directoryStats(name: string): BigIntStats | undefined {
  try {
    return lstatSync(name, { bigint: true, throwIfNoEntry: false });
  } catch (error) {
    const code = errnoOf(error);
    if (code === 'ENOENT' || code === 'ENOTDIR' || code === 'ESTALE') return undefined;
    if (code === 'ENAMETOOLONG') invalidPath(NAME_LIMIT);
    systemFailure(error, 'cannot inspect the workspace directory');
  }
}

type EntryState = 'same' | 'missing' | 'changed';

/** Whether `name` still resolves to the directory that was opened under it. */
function directoryState(name: string, identity: FileIdentity): EntryState {
  const stats = directoryStats(name);
  if (stats === undefined) return 'missing';
  if (!stats.isDirectory() || stats.isSymbolicLink() || !sameIdentity(identityOf(stats), identity)) return 'changed';
  return 'same';
}

/**
 * Read the current directory.
 *
 * The cwd is pinned to an opened inode, so a vanished or replaced path cannot
 * redirect this read; the error codes are kept for parity with a disappearing
 * remote mount.
 */
function readCurrentDirectory(): Dirent[] {
  try {
    return readdirSync('.', { withFileTypes: true });
  } catch (error) {
    const code = errnoOf(error);
    if (code === 'ENOENT' || code === 'ENOTDIR' || code === 'ESTALE') return [];
    systemFailure(error, 'cannot read the workspace directory');
  }
}

type ReadEntry = 'entered' | 'skipped' | 'missing';

/**
 * Enter one child directory on the read path.
 *
 * Unlike `enterCwd` (whose write-path callers treat any failure as a conflict),
 * a failed `chdir` here leaves the process cwd on the still-verified parent, so
 * a name that vanished or was replaced between the `lstat` recheck and `chdir`
 * is a safe degradation:
 *
 * - `ENOENT`/`ESTALE`: the name is gone. A scan subtree is skipped, a layout or
 *   filter directory is `missing` (empty page).
 * - `ENOTDIR`/`ELOOP`: the name now resolves to a non-directory. A scan subtree
 *   is skipped; a layout level is `409 file_conflict`, a filter is
 *   `400 invalid_file_path`.
 * - `ENAMETOOLONG`: the caller's path, not a race (`400 invalid_file_path`).
 * - anything else stays an internal error (`systemFailure`).
 *
 * A *successful* `chdir` is not trusted by itself: the caller compares the cwd
 * identity with the opened inode and still aborts on a mismatch.
 */
function enterCwdForRead(component: string, layer: Layer): ReadEntry {
  try {
    process.chdir(component);
    return 'entered';
  } catch (error) {
    const code = errnoOf(error);
    if (code === 'ENAMETOOLONG') invalidPath(NAME_LIMIT);
    if (code === 'ENOENT' || code === 'ESTALE') return layer === 'scan' ? 'skipped' : 'missing';
    if (code === 'ELOOP' || code === 'ENOTDIR') {
      if (layer === 'scan') return 'skipped';
      if (layer === 'layout') conflict(UNMANAGED);
      invalidPath(NOT_DIRECTORY);
    }
    systemFailure(error, 'cannot enter the workspace directory');
  }
}

/**
 * Open one child directory relative to the anchored cwd and enter it.
 *
 * The descriptor is pinned by `(dev, ino)` and compared against `lstat(name)`
 * before `chdir` follows the name. A name that was swapped after the open but
 * before the recheck is a missing/changed entry, and the caller stays in the
 * still-verified parent. `chdir` itself follows symlinks, so its identity
 * comparison is the real entry gate: if it fails, the cwd no longer names a
 * directory this walk opened and the parent cannot be reached safely. That case
 * aborts the whole request (`409 file_conflict`) instead of reading on.
 */
function enterDirectory(
  component: string,
  depth: number,
  layer: Layer,
  hooks: ConfinedReadHooks,
  parentIdentity: FileIdentity,
): EnterOutcome {
  let descriptor: number;
  try {
    descriptor = openSync(component, DIRECTORY_FLAGS);
  } catch (error) {
    const code = errnoOf(error);
    if (code === 'ENAMETOOLONG') invalidPath(NAME_LIMIT);
    if (code === 'ENOENT' || code === 'ESTALE') return layer === 'scan' ? { kind: 'skipped' } : { kind: 'missing' };
    if (layer === 'scan' && (code === 'ELOOP' || code === 'ENOTDIR')) return { kind: 'skipped' };
    if (code === 'ELOOP' || code === 'ENOTDIR') {
      if (layer === 'layout') conflict(UNMANAGED);
      invalidPath(NOT_DIRECTORY);
    }
    systemFailure(error, 'cannot open the workspace directory');
  }
  try {
    const identity = directoryIdentity(descriptor);
    hooks.afterOpen?.(component, depth);
    const state = directoryState(component, identity);
    if (state === 'missing') return layer === 'scan' ? { kind: 'skipped' } : { kind: 'missing' };
    if (state === 'changed') {
      if (layer === 'layout') conflict(UNMANAGED);
      if (layer === 'filter') invalidPath(NOT_DIRECTORY);
      return { kind: 'skipped' };
    }
    hooks.beforeEnter?.(component, depth);
    const entered = enterCwdForRead(component, layer);
    // A failed `chdir` leaves the cwd on the verified parent; only a success
    // must then prove that the cwd is the inode this walk opened.
    if (entered !== 'entered') return { kind: entered };
    if (!sameIdentity(cwdIdentity(CHANGED), identity)) conflict(CHANGED);
    return { kind: 'entered', level: { component, identity, parentIdentity } };
  } finally {
    closeSync(descriptor);
  }
}

/** Return to the recorded parent and prove the cwd still names it. */
function leaveDirectory(level: EnteredLevel): void {
  enterCwd('..', CHANGED);
  if (!sameIdentity(cwdIdentity(CHANGED), level.parentIdentity)) conflict(CHANGED);
}

function tooLarge(maxEntries: number): never {
  throw new SwarmError('file_too_large', `list visits more than ${maxEntries} entries (operation: list).`);
}

/**
 * Collect regular files below the current directory.
 *
 * The cwd is always a directory this walk opened itself, so every relative name
 * is resolved inside the anchored tree. Symlinks are neither returned nor
 * followed; a subtree whose name no longer resolves to the opened inode after
 * it was listed is dropped as a whole.
 */
function walkCurrentDirectory(
  context: WalkContext,
  physical: string,
  prefix: readonly string[],
  depth: number,
  currentIdentity: FileIdentity,
): void {
  for (const child of readCurrentDirectory()) {
    context.counter.visited += 1;
    if (context.counter.visited > context.maxEntries) tooLarge(context.maxEntries);
    // Temporary names count toward the budget but are never content.
    if (isWorkspaceTempName(child.name)) continue;
    const stats = entryStats(child.name);
    if (stats === undefined || stats.isSymbolicLink()) continue;
    if (stats.isDirectory()) {
      const childDepth = depth + 1;
      if (context.filterLength + childDepth > MAX_WORKSPACE_SEGMENTS) invalidPath(DEPTH_LIMIT);
      const childPhysical = join(physical, child.name);
      context.hooks.beforeRead?.(childPhysical);
      const opened = enterDirectory(child.name, childDepth, 'scan', context.hooks, currentIdentity);
      if (opened.kind !== 'entered') continue;
      const mark = context.entries.length;
      const segments = [...prefix, child.name];
      walkCurrentDirectory(context, childPhysical, segments, childDepth, opened.level.identity);
      context.hooks.afterList?.(childPhysical);
      leaveDirectory(opened.level);
      // The listed subtree must still be reachable under the name we used: if
      // the name was moved or replaced while the subtree was read, the cwd was
      // pinned to the original inode, so its entries may no longer belong to the
      // workspace the next request will see. Drop them instead of mixing views.
      if (directoryState(child.name, opened.level.identity) !== 'same') context.entries.length = mark;
      continue;
    }
    if (stats.isFile()) {
      const segments = [...prefix, child.name];
      if (segments.length > MAX_WORKSPACE_SEGMENTS) invalidPath(DEPTH_LIMIT);
      context.entries.push({ segments, sizeBytes: stats.size });
    }
  }
}

function traverse(options: ConfinedReadOptions, hooks: ConfinedReadHooks): ConfinedReadResult {
  const { anchor, sandboxId, filter, maxEntries } = options;
  validateAnchor(anchor);
  validateComponent(sandboxId);
  for (const segment of filter) validateComponent(segment);
  if (filter.length > MAX_WORKSPACE_SEGMENTS) invalidPath(DEPTH_LIMIT);
  if (!Number.isSafeInteger(maxEntries) || maxEntries < 1)
    throw new Error('confined read entry budget must be a positive integer.');

  const entries: ConfinedReadEntry[] = [];
  const counter: ReadCounter = { visited: 0 };
  const levels: LevelFrame[] = [];

  let anchorDescriptor: number;
  try {
    anchorDescriptor = openSync(anchor, DIRECTORY_FLAGS);
  } catch (error) {
    if (errnoOf(error) === 'ENAMETOOLONG') invalidPath(NAME_LIMIT);
    conflict('workspace root is not a real directory.');
  }
  let anchorIdentity: FileIdentity;
  try {
    anchorIdentity = directoryIdentity(anchorDescriptor);
  } finally {
    closeSync(anchorDescriptor);
  }
  enterCwd(anchor, CHANGED);
  if (!sameIdentity(cwdIdentity(CHANGED), anchorIdentity)) conflict('workspace root changed while reading.');

  let parentIdentity = anchorIdentity;
  let physical = anchor;
  // The layout below the anchor is fixed: `<anchor>/<sandboxId>/workspace`.
  for (const component of [sandboxId, 'workspace'] as const) {
    physical = join(physical, component);
    const opened = enterDirectory(component, levels.length, 'layout', hooks, parentIdentity);
    if (opened.kind !== 'entered') return { status: 'missing' };
    levels.push({ ...opened.level, mark: entries.length });
    parentIdentity = opened.level.identity;
  }
  for (const component of filter) {
    physical = join(physical, component);
    const opened = enterDirectory(component, levels.length, 'filter', hooks, parentIdentity);
    if (opened.kind !== 'entered') return { status: 'missing' };
    levels.push({ ...opened.level, mark: entries.length });
    parentIdentity = opened.level.identity;
  }

  const start = levels[levels.length - 1];
  if (start === undefined) throw new Error('confined read entered no workspace directory.');
  hooks.beforeRead?.(physical);
  walkCurrentDirectory(
    { entries, counter, hooks, maxEntries, filterLength: filter.length },
    physical,
    filter,
    0,
    start.identity,
  );
  hooks.afterList?.(physical);

  for (let index = levels.length - 1; index >= 0; index -= 1) {
    const level = levels[index] as LevelFrame;
    leaveDirectory(level);
    // The same post-listing check as a subtree: a layout or filter level that
    // no longer names the opened inode discards every entry read through it.
    if (directoryState(level.component, level.identity) !== 'same') entries.length = level.mark;
  }
  return { status: 'ok', entries, visited: counter.visited };
}

/**
 * List regular files below one `/workspace`-relative filter directory.
 *
 * The walk is anchored at `anchor`: each component is opened with `O_NOFOLLOW`,
 * pinned by `(dev, ino)`, entered only after the name still matches the opened
 * inode, and the cwd is compared again right after `chdir`. Directory names are
 * never resolved by absolute path, so a parent swapped for a symlink during the
 * scan cannot redirect the read outside the managed root.
 *
 * `missing` means the layout or filter directory does not exist (an empty page
 * for the caller). A replacement detected while entering is a layout conflict
 * or an invalid filter path; a replacement detected right after `chdir` aborts
 * the whole request because the parent can no longer be reached safely.
 *
 * Only run this in a dedicated process or a test: it changes the process cwd
 * and restores it before returning.
 */
export function readConfined(options: ConfinedReadOptions): ConfinedReadResult {
  const hooks = options.hooks ?? {};
  const original = process.cwd();
  let result: ConfinedReadResult | undefined;
  let failure: unknown;
  let failed = false;
  try {
    result = traverse(options, hooks);
  } catch (error) {
    failed = true;
    failure = error;
  }
  try {
    process.chdir(original);
  } catch (error) {
    // Never mask the primary failure: a request that already failed keeps its
    // typed error; only a successful one fails on an unrestorable cwd.
    if (!failed) throw new Error('cannot restore the process working directory.', { cause: error });
  }
  if (failed) throw failure;
  if (result === undefined) throw new Error('confined workspace read produced no result.');
  return result;
}
