import { createHash } from 'node:crypto';
import { lstatSync, mkdirSync, readFileSync, readdirSync, realpathSync, rmSync, statfsSync } from 'node:fs';
import { join } from 'node:path';
import { SandboxError } from '../instance/types.js';

export const VAULT_CA_ROOT = '/run/peri-vault-ca';
const TMPFS_MAGIC = 0x01021994;
const CA_MOUNT_OPTIONS = ['rw', 'nodev', 'nosuid', 'noexec'];

const linuxMount = {
  platform: process.platform,
  filesystemType: (path: string) => statfsSync(path).type,
  mountInfo: () => readFileSync('/proc/self/mountinfo', 'utf8'),
};

/** 不创建挂载点；必须命中专用 tmpfs 的根，而不是任意 tmpfs 下的子目录。 */
export function requireVaultCaRoot(root = VAULT_CA_ROOT, system = linuxMount): string {
  try {
    if (system.platform === 'linux' && realpathSync(root) === root) {
      const entry = lstatSync(root);
      if (
        entry.isDirectory() &&
        entry.uid === process.getuid?.() &&
        entry.gid === process.getgid?.() &&
        (entry.mode & 0o7777) === 0o700 &&
        system.filesystemType(root) === TMPFS_MAGIC
      ) {
        const mounts = system
          .mountInfo()
          .split('\n')
          .map((line) => line.split(' '))
          .filter((fields) => fields[4] === root);
        const mount = mounts[0];
        if (
          mounts.length === 1 &&
          mount[3] === '/' &&
          mount[mount.indexOf('-') + 1] === 'tmpfs' &&
          CA_MOUNT_OPTIONS.every((option) => mount[5].split(',').includes(option))
        )
          return root;
      }
    }
  } catch {
    // 挂载状态无法确认时，与挂载缺失一样拒绝。不要转发底层路径或错误。
  }
  throw new SandboxError('vault_provider_unsupported', 'Vault requires a private, dedicated Linux CA tmpfs.');
}

function runPrefix(sandboxesRoot: string): string {
  return `${createHash('sha256').update(sandboxesRoot).digest('hex')}-`;
}

export function createVaultCaRun(root: string, sandboxesRoot: string, runId: string): string {
  const dir = join(root, `${runPrefix(sandboxesRoot)}${runId}`);
  mkdirSync(dir, { mode: 0o700 });
  return dir;
}

/** 仅在同一个 sandbox root 的旧 boot 已确认停止、且持有 boot 锁时调用。 */
export function removeStoppedVaultCaRuns(root: string, sandboxesRoot: string): void {
  const prefix = runPrefix(sandboxesRoot);
  for (const entry of readdirSync(root, { withFileTypes: true })) {
    if (
      entry.isDirectory() &&
      entry.name.startsWith(prefix) &&
      /^run_[a-f0-9]{24}$/.test(entry.name.slice(prefix.length))
    )
      rmSync(join(root, entry.name), { recursive: true, force: true });
  }
}
