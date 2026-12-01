import { closeSync, constants, fstatSync, openSync } from 'node:fs';
import { SwarmError } from './errors.js';

/** 持久 sandbox 根只有一个 Bun owner。锁不落文件，也不占 Swarm 维护用的 socket 目录。 */
export async function lockVaultBoot(root: string): Promise<() => void> {
  let fd: number | undefined;
  try {
    const { dlopen, FFIType } = await import('bun:ffi');
    const lib = dlopen(process.platform === 'darwin' ? '/usr/lib/libSystem.B.dylib' : 'libc.so.6', {
      flock: { args: [FFIType.i32, FFIType.i32], returns: FFIType.i32 },
    });
    try {
      fd = openSync(root, constants.O_RDONLY | constants.O_DIRECTORY | constants.O_NOFOLLOW);
      const entry = fstatSync(fd);
      if (entry.uid !== process.getuid?.() || (entry.mode & 0o777) !== 0o700 || lib.symbols.flock(fd, 2 | 4) !== 0)
        throw new Error();
    } finally {
      lib.close();
    }
  } catch {
    if (fd !== undefined) closeSync(fd);
    throw new SwarmError('conflict', '无法独占 Vault sandbox 根；拒绝启动第二个 owner。');
  }
  const locked = fd;
  return () => {
    if (fd === undefined) return;
    fd = undefined;
    closeSync(locked);
  };
}
