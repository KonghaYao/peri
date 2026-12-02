import { type BigIntStats, constants, fstatSync, statSync } from 'node:fs';
import { SwarmError } from './errors.js';

/**
 * Directory opens that never follow the last component. Every path segment is
 * opened this way before it is entered, so a symlink swapped in after an
 * earlier check is a detectable failure instead of an escape.
 */
export const DIRECTORY_FLAGS = constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW;

/**
 * Maximum number of `/workspace`-relative components of one logical path.
 *
 * Shared by the strict write-path validation and the read walker's depth
 * budget. It lives here (not in `files.ts`) so the confined read module can
 * enforce it without importing its own caller.
 */
export const MAX_WORKSPACE_SEGMENTS = 128;

/** Fixed-length temp names keep the commit independent of the target name (NAME_MAX). */
const TEMP_NAME_PATTERN = /^\.peri-[a-f0-9]{24}\.tmp$/;

/**
 * Whether a directory entry is a write-path temporary file.
 *
 * Only the fixed shape is hidden from listings: a user file that merely looks
 * like `.peri-xyz.tmp` is ordinary content.
 */
export function isWorkspaceTempName(name: string): boolean {
  return TEMP_NAME_PATTERN.test(name);
}

/** `(device, inode)` pair identifying one opened directory. */
export interface FileIdentity {
  readonly device: bigint;
  readonly inode: bigint;
}

export function errnoOf(error: unknown): string | undefined {
  return (error as NodeJS.ErrnoException | undefined)?.code;
}

export function conflict(message: string): never {
  throw new SwarmError('file_conflict', message);
}

export function invalidPath(message: string): never {
  throw new SwarmError('invalid_file_path', message);
}

/**
 * Name-length failures are the caller's path being unsupported on this
 * platform, not a race; everything else stays an ordinary error (HTTP 500).
 */
export function systemFailure(error: unknown, message: string): never {
  if (errnoOf(error) === 'ENAMETOOLONG') invalidPath('a workspace path component exceeds the platform name limit.');
  throw new Error(message, { cause: error });
}

export function identityOf(stats: BigIntStats): FileIdentity {
  return { device: stats.dev, inode: stats.ino };
}

export function directoryIdentity(descriptor: number): FileIdentity {
  return identityOf(fstatSync(descriptor, { bigint: true }));
}

export function sameIdentity(left: FileIdentity, right: FileIdentity): boolean {
  return left.device === right.device && left.inode === right.inode;
}

/** `chdir`/cwd probing failures are layout races, not internal errors. */
export function enterCwd(path: string, message: string): void {
  try {
    process.chdir(path);
  } catch {
    conflict(message);
  }
}

export function cwdIdentity(message: string): FileIdentity {
  try {
    return identityOf(statSync('.', { bigint: true }));
  } catch {
    conflict(message);
  }
}
