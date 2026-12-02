import { randomBytes } from 'node:crypto';
import {
  type BigIntStats,
  closeSync,
  fstatSync,
  fsyncSync,
  linkSync,
  lstatSync,
  mkdirSync,
  openSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { isAbsolute } from 'node:path';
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
  sameIdentity,
  systemFailure,
} from './confined-path.js';
import { SwarmError } from './errors.js';

const TEMP_NAME_ATTEMPTS = 5;

/** Test-only observation points; production code passes no hooks. */
export interface ConfinedWriteHooks {
  /** After the directory was opened and pinned, before `chdir` enters it. */
  afterOpen?: (component: string, depth: number) => void;
  /** After `rename` committed the target, before the final location recheck. */
  afterCommit?: () => void;
  /**
   * After the rollback confirmed the target is still this write's inode,
   * before the entry is moved to a private name for the second check.
   */
  beforeCommittedRollback?: () => void;
  /**
   * After the moved entry was found to belong to another writer, before the
   * rollback tries to restore it to the target.
   */
  beforeCommittedRollbackRestore?: () => void;
}

export interface ConfinedWriteOptions {
  /** Managed root, expected to be a canonical absolute path. */
  readonly anchor: string;
  /** Relative components below the anchor; the last one is the file name. */
  readonly components: readonly string[];
  readonly bytes: Buffer;
  readonly hooks?: ConfinedWriteHooks;
}

/** Path-shaped failures after entry: too-long names are 400, the rest conflicts. */
function entryFailure(error: unknown, message: string): never {
  if (errnoOf(error) === 'ENAMETOOLONG') invalidPath('a workspace path component exceeds the platform name limit.');
  conflict(message);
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
    enterCwd(component, 'workspace directory changed while writing.');
    const current = cwdIdentity('workspace directory changed while writing.');
    if (!sameIdentity(current, identity)) conflict('workspace directory changed while writing.');
    pinned.push(identity);
  } finally {
    closeSync(descriptor);
  }
}

/**
 * 以当前固定 cwd 重开每一级的原始目录项，再核对到达的根和部署 anchor。
 * `..` 从实际 cwd 解析，不经用户命名的中间路径；最后一段仍以 O_NOFOLLOW 打开。
 * 这样即使合法逻辑路径超过平台一次系统调用的 PATH_MAX，也不需要拼成长物理路径。
 */
function verifyLocation(anchor: string, components: readonly string[], pinned: readonly FileIdentity[]): void {
  const height = pinned.length - 1;
  const changed = 'workspace directory changed while writing.';
  if (!sameIdentity(cwdIdentity(changed), pinned[height] as FileIdentity)) conflict(changed);
  const ancestor = height === 0 ? '.' : '../'.repeat(height);
  let root: number;
  try {
    root = openSync(ancestor, DIRECTORY_FLAGS);
  } catch {
    conflict(changed);
  }
  try {
    if (!sameIdentity(directoryIdentity(root), pinned[0] as FileIdentity)) conflict(changed);
  } finally {
    closeSync(root);
  }
  for (let depth = 0; depth < pinned.length; depth += 1) {
    const prefix = depth === 0 ? anchor : `${'../'.repeat(height - depth + 1)}${components[depth - 1]}`;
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

/** One temp file and the inode it was created with; the identity proves ownership later. */
interface TemporaryFile {
  readonly name: string;
  readonly identity: FileIdentity;
}

/**
 * Generate one private temporary name for the current directory.
 *
 * The name is not derived from the target: a target close to NAME_MAX would
 * otherwise make the temp name itself invalid. Callers create the entry
 * exclusively and retry on collision.
 */
function temporaryName(): string {
  const name = `.peri-${randomBytes(12).toString('hex')}.tmp`;
  if (!isWorkspaceTempName(name)) throw new Error('generated an invalid temporary file name.');
  return name;
}

/**
 * Write the bytes to a fresh, short-named temp file in the current directory
 * and return its name and inode.
 *
 * The name is not derived from the target: a target close to NAME_MAX would
 * otherwise make the temp name itself invalid. The inode is captured before the
 * descriptor closes so a later rollback can tell this write's file apart from a
 * file another writer renamed over the target.
 */
function writeTemporary(bytes: Buffer): TemporaryFile {
  for (let attempt = 0; attempt < TEMP_NAME_ATTEMPTS; attempt += 1) {
    const name = temporaryName();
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
      const identity = identityOf(fstatSync(descriptor, { bigint: true }));
      closeSync(descriptor);
      return { name, identity };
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
 * Allocate an unused private name for the rollback quarantine, or `undefined`
 * when every attempt collided.
 */
function allocateQuarantineName(): string | undefined {
  for (let attempt = 0; attempt < TEMP_NAME_ATTEMPTS; attempt += 1) {
    const name = temporaryName();
    if (lstatSync(name, { bigint: true, throwIfNoEntry: false }) === undefined) return name;
  }
  return undefined;
}

/**
 * Best-effort cleanup after a failed post-commit recheck.
 *
 * An uncommitted write removes its own temp file by name. A committed write
 * first confirms the target still is this write's inode, then moves the
 * directory entry to a private name and re-checks it there: Node cannot unlink
 * by inode, so deleting by path right after the check would remove a file that
 * another writer renamed over the target in between. Only an inode this
 * process wrote is ever unlinked. A replacement that slipped in after the
 * ownership check is moved aside, detected by the second check, and restored
 * with a hard link, whose `EEXIST` semantics never replace a target another
 * writer created meanwhile. When the target already exists or the filesystem
 * cannot link, the entry stays under the private name and is never deleted.
 * A successful restore keeps that name too: unlinking by path cannot pick only
 * the name still pointing at this inode, so it could delete a file another
 * writer renamed there in between. Target and private name then are two hard
 * links to one inode. A crash between the move and the restore can still leave
 * the entry behind under that name.
 */
function rollback(committed: boolean, target: string, temporary: TemporaryFile, hooks: ConfinedWriteHooks): void {
  try {
    if (!committed) {
      unlinkSync(temporary.name);
      return;
    }
    const current = lstatSync(target, { bigint: true, throwIfNoEntry: false });
    if (current === undefined || !current.isFile() || !sameIdentity(identityOf(current), temporary.identity)) return;
    hooks.beforeCommittedRollback?.();
    const quarantine = allocateQuarantineName();
    if (quarantine === undefined) return;
    try {
      renameSync(target, quarantine);
    } catch {
      return;
    }
    const moved = lstatSync(quarantine, { bigint: true, throwIfNoEntry: false });
    if (moved !== undefined && sameIdentity(identityOf(moved), temporary.identity)) {
      unlinkSync(quarantine);
      return;
    }
    hooks.beforeCommittedRollbackRestore?.();
    try {
      linkSync(quarantine, target);
    } catch {
      // target exists, or this filesystem cannot link: keep the entry under
      // the private name; never replace or delete another writer's file.
      return;
    }
    // Keep the private name after a successful restore. Unlinking it by path
    // could delete a file that another writer renamed onto that name in
    // between; the target and this name are hard links to the same inode.
  } catch {
    // Best effort; the conflict below is the primary outcome.
  }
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
 * Concurrent writes to the same target commit in rename order and the last
 * rename wins. The final check therefore asserts "a regular file is there", not
 * "my inode is there": comparing inodes there would make peers delete each
 * other's committed file. The caller serializes same-target writes within this
 * bridge process only; other processes are not covered.
 *
 * The recheck window is best effort. When the recheck fails, the rollback only
 * deletes an inode this process wrote: the target is moved to a private
 * temporary name and re-checked there, and a replacement found at that point is
 * restored with a hard link that never overwrites a newer target. The previous
 * content is not restored (the commit already replaced it), and a successful
 * link keeps the moved entry under that private name as a second name for the
 * same inode.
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
    enterCwd(anchor, 'workspace directory changed while writing.');
    if (!sameIdentity(cwdIdentity('workspace directory changed while writing.'), anchorIdentity))
      conflict('workspace root changed while writing.');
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
        renameSync(temporary.name, target);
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
      // Relative to the still-open cwd: this also reaches the file when the
      // containing directory was moved outside the workspace.
      rollback(committed, target, temporary, hooks);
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
