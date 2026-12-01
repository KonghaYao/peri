import { randomBytes } from 'node:crypto';
import {
  type BigIntStats,
  closeSync,
  constants,
  fstatSync,
  fsyncSync,
  lstatSync,
  mkdirSync,
  openSync,
  renameSync,
  statSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { isAbsolute, join } from 'node:path';
import { SwarmError } from './errors.js';

/**
 * Directory opens that never follow the last component. Every path segment is
 * opened this way before it is entered, so a symlink swapped in after an
 * earlier check is a detectable failure instead of an escape.
 */
const DIRECTORY_FLAGS = constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW;
const TEMP_NAME_ATTEMPTS = 5;
/** Fixed-length temp names keep the commit independent of the target name (NAME_MAX). */
const TEMP_NAME_PATTERN = /^\.peri-[a-f0-9]{24}\.tmp$/;

/** Test-only observation points; production code passes no hooks. */
export interface ConfinedWriteHooks {
  /** After the directory was opened and pinned, before `chdir` enters it. */
  afterOpen?: (component: string, depth: number) => void;
  /** After `rename` committed the target, before the final location recheck. */
  afterCommit?: () => void;
}

export interface ConfinedWriteOptions {
  /** Managed root, expected to be a canonical absolute path. */
  readonly anchor: string;
  /** Relative components below the anchor; the last one is the file name. */
  readonly components: readonly string[];
  readonly bytes: Buffer;
  readonly hooks?: ConfinedWriteHooks;
}

interface FileIdentity {
  readonly device: bigint;
  readonly inode: bigint;
}

function errnoOf(error: unknown): string | undefined {
  return (error as NodeJS.ErrnoException | undefined)?.code;
}

function conflict(message: string): never {
  throw new SwarmError('file_conflict', message);
}

function invalidPath(message: string): never {
  throw new SwarmError('invalid_file_path', message);
}

/**
 * Name-length failures are the caller's path being unsupported on this
 * platform, not a race; everything else stays an ordinary error (HTTP 500).
 */
function systemFailure(error: unknown, message: string): never {
  if (errnoOf(error) === 'ENAMETOOLONG') invalidPath('a workspace path component exceeds the platform name limit.');
  throw new Error(message, { cause: error });
}

/** Path-shaped failures after entry: too-long names are 400, the rest conflicts. */
function entryFailure(error: unknown, message: string): never {
  if (errnoOf(error) === 'ENAMETOOLONG') invalidPath('a workspace path component exceeds the platform name limit.');
  conflict(message);
}

function identityOf(stats: BigIntStats): FileIdentity {
  return { device: stats.dev, inode: stats.ino };
}

function directoryIdentity(descriptor: number): FileIdentity {
  return identityOf(fstatSync(descriptor, { bigint: true }));
}

function sameIdentity(left: FileIdentity, right: FileIdentity): boolean {
  return left.device === right.device && left.inode === right.inode;
}

/** `chdir`/cwd probing failures are layout races, not internal errors. */
function enterCwd(path: string): void {
  try {
    process.chdir(path);
  } catch {
    conflict('workspace directory changed while writing.');
  }
}

function cwdIdentity(): FileIdentity {
  try {
    return identityOf(statSync('.', { bigint: true }));
  } catch {
    conflict('workspace directory changed while writing.');
  }
}

function validateAnchor(anchor: string): void {
  if (!isAbsolute(anchor) || anchor.includes('\0')) throw new Error('workspace anchor must be an absolute path.');
}

function validateComponents(components: readonly string[]): void {
  if (components.length === 0) invalidPath('path must name a file under /workspace.');
  for (const component of components) {
    if (component.length === 0 || component === '.' || component === '..')
      invalidPath('path must not contain empty, `.` or `..` segments.');
    if (component.includes('/') || component.includes('\\') || component.includes('\0'))
      invalidPath('path must be a plain file path under /workspace.');
  }
}

/**
 * Open one path component as a directory, creating it 0700 when missing.
 *
 * The created directory is never trusted: the `mkdir` result is irrelevant and
 * the caller pins the descriptor it actually opened.
 */
function openDirectory(component: string): number {
  try {
    return openSync(component, DIRECTORY_FLAGS);
  } catch (error) {
    if (errnoOf(error) !== 'ENOENT') entryFailure(error, 'workspace layout is not a managed directory.');
  }
  try {
    mkdirSync(component, { mode: 0o700 });
  } catch (error) {
    if (errnoOf(error) !== 'EEXIST') entryFailure(error, 'workspace layout is not a managed directory.');
  }
  try {
    return openSync(component, DIRECTORY_FLAGS);
  } catch (error) {
    entryFailure(error, 'workspace layout is not a managed directory.');
  }
}

/**
 * Enter one component: pin the opened directory, `chdir` into it, then prove
 * the cwd still names the pinned directory. `chdir` follows symlinks, so this
 * comparison is what turns a validate-then-enter race into a conflict.
 */
function enterDirectory(component: string, depth: number, pinned: FileIdentity[], hooks: ConfinedWriteHooks): void {
  const descriptor = openDirectory(component);
  try {
    const identity = directoryIdentity(descriptor);
    hooks.afterOpen?.(component, depth);
    enterCwd(component);
    const current = cwdIdentity();
    if (!sameIdentity(current, identity)) conflict('workspace directory changed while writing.');
    pinned.push(identity);
  } finally {
    closeSync(descriptor);
  }
}

/**
 * Re-open every pinned level by absolute path with `O_NOFOLLOW` and compare
 * identities. Each level is opened separately, so replacing an intermediate
 * directory with a symlink (or with another directory) fails at that level.
 */
function verifyLocation(anchor: string, components: readonly string[], pinned: readonly FileIdentity[]): void {
  for (let depth = 0; depth < pinned.length; depth += 1) {
    const prefix = depth === 0 ? anchor : join(anchor, ...components.slice(0, depth));
    let descriptor: number;
    try {
      descriptor = openSync(prefix, DIRECTORY_FLAGS);
    } catch (error) {
      if (errnoOf(error) === 'ENAMETOOLONG') invalidPath('a workspace path component exceeds the platform name limit.');
      conflict('workspace directory changed while writing.');
    }
    try {
      const expected = pinned[depth] as FileIdentity;
      if (!sameIdentity(directoryIdentity(descriptor), expected))
        conflict('workspace directory changed while writing.');
    } finally {
      closeSync(descriptor);
    }
  }
}

/**
 * Write the bytes to a fresh, short-named temp file in the current directory
 * and return its name.
 *
 * The name is not derived from the target: a target close to NAME_MAX would
 * otherwise make the temp name itself invalid.
 */
function writeTemporary(bytes: Buffer): string {
  for (let attempt = 0; attempt < TEMP_NAME_ATTEMPTS; attempt += 1) {
    const name = `.peri-${randomBytes(12).toString('hex')}.tmp`;
    if (!TEMP_NAME_PATTERN.test(name)) throw new Error('generated an invalid temporary file name.');
    let descriptor: number;
    try {
      descriptor = openSync(name, 'wx', 0o600);
    } catch (error) {
      if (errnoOf(error) === 'EEXIST') continue;
      systemFailure(error, 'cannot create the workspace temporary file');
    }
    try {
      writeFileSync(descriptor, bytes);
      fsyncSync(descriptor);
      closeSync(descriptor);
      return name;
    } catch (error) {
      try {
        closeSync(descriptor);
      } catch {
        // Closing failure must not mask the primary error.
      }
      try {
        unlinkSync(name);
      } catch {
        // The temp file may already be gone.
      }
      systemFailure(error, 'cannot write the workspace temporary file');
    }
  }
  throw new SwarmError('file_conflict', 'cannot allocate a temporary workspace file.');
}

/**
 * Create or replace one regular file below a managed workspace anchor.
 *
 * Trusts no path component: every directory is opened with `O_NOFOLLOW`,
 * pinned by `(dev, ino)`, entered with `chdir`, and re-verified. The temp file
 * and the commit are both preceded by a full identity recheck of the chain; if
 * any level was moved or replaced, the write is rolled back relative to the
 * still-open cwd and reported as `file_conflict`.
 *
 * Concurrent writes to the same target are serialized by `rename` only for the
 * final directory entry: the last rename wins and every writer succeeds. The
 * final check therefore asserts "a regular file is there", not "my inode is
 * there"; comparing inodes would make peers delete each other's committed file.
 *
 * Only run this in a dedicated process: it changes the process cwd.
 */
export function writeConfined(options: ConfinedWriteOptions): void {
  const { anchor, components, bytes } = options;
  const hooks = options.hooks ?? {};
  validateAnchor(anchor);
  validateComponents(components);

  const pinned: FileIdentity[] = [];
  let anchorDescriptor: number | undefined;
  try {
    try {
      anchorDescriptor = openSync(anchor, DIRECTORY_FLAGS);
    } catch (error) {
      if (errnoOf(error) === 'ENAMETOOLONG') invalidPath('a workspace path component exceeds the platform name limit.');
      conflict('workspace root is not a real directory.');
    }
    const anchorIdentity = directoryIdentity(anchorDescriptor);
    enterCwd(anchor);
    if (!sameIdentity(cwdIdentity(), anchorIdentity)) conflict('workspace root changed while writing.');
    pinned.push(anchorIdentity);

    for (let depth = 0; depth < components.length - 1; depth += 1) {
      enterDirectory(components[depth] as string, depth, pinned, hooks);
    }

    const target = components[components.length - 1] as string;
    let existing: BigIntStats | undefined;
    try {
      existing = lstatSync(target, { bigint: true, throwIfNoEntry: false });
    } catch (error) {
      systemFailure(error, 'cannot inspect the workspace target');
    }
    if (existing !== undefined && (existing.isSymbolicLink() || !existing.isFile()))
      conflict('target exists and is not a regular file.');

    verifyLocation(anchor, components, pinned);
    const temporary = writeTemporary(bytes);
    let committed = false;
    try {
      verifyLocation(anchor, components, pinned);
      try {
        renameSync(temporary, target);
      } catch (error) {
        const code = errnoOf(error);
        if (code === 'ENAMETOOLONG') invalidPath('a workspace path component exceeds the platform name limit.');
        // The target turned into a directory (or its parent into a file)
        // between the check and the commit: a path conflict, not a bridge bug.
        if (code === 'EISDIR' || code === 'ENOTDIR' || code === 'EEXIST')
          conflict('target exists and is not a regular file.');
        throw error;
      }
      committed = true;
      hooks.afterCommit?.();
      verifyLocation(anchor, components, pinned);
      let final: BigIntStats;
      try {
        final = lstatSync(target, { bigint: true });
      } catch {
        conflict('workspace target changed while writing.');
      }
      // Deliberately no inode comparison: concurrent writes to the same path
      // commit in rename order and the last rename wins. Both requests must
      // report 200, so a file written by a peer is success, not a conflict.
      if (!final.isFile()) conflict('workspace target changed while writing.');
    } catch (error) {
      try {
        // Relative to the still-open cwd: this also removes the file when the
        // containing directory was moved outside the workspace.
        unlinkSync(committed ? target : temporary);
      } catch {
        // Best effort; the conflict below is the primary outcome.
      }
      throw error;
    }
  } finally {
    if (anchorDescriptor !== undefined) {
      try {
        closeSync(anchorDescriptor);
      } catch {
        // Closing failure must not mask the primary outcome.
      }
    }
  }
}
