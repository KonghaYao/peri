import { accessSync, closeSync, constants, lstatSync, mkdirSync, openSync, readFileSync, realpathSync, readdirSync, rmdirSync, statfsSync, writeFileSync } from 'node:fs';
import { createHash, randomBytes } from 'node:crypto';
import { join, resolve } from 'node:path';
import type { VaultScopes } from './provider.js';
import { SandboxError } from '../instance/types.js';

const CGROUP2_MAGIC = 0x63677270;
const SCOPE_NAME = /^(sbx_[a-f0-9]{32})-[a-f0-9]{32}$/;
const BOOT_ID = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/;

function unconfirmed(): SandboxError {
  return new SandboxError('stop_incomplete', '无法确认专用 Vault cgroup 已退出。');
}

/** Linux 的可信范围覆盖另建 session / PID namespace 的 bwrap 后端。 */
export class LinuxVaultScopes implements VaultScopes {
  readonly identity: string;
  private readonly inode: string;

  static forCurrentProcess(root: string): LinuxVaultScopes {
    const entry = readFileSync('/proc/self/cgroup', 'utf8').split('\n').find((line) => line.startsWith('0::/'));
    if (entry === undefined || entry.slice(3).split('/').some((part) => part === '..' || part === '.'))
      throw unconfirmed();
    const inode = lstatSync(root, { bigint: true });
    const tag = createHash('sha256').update(`${inode.dev}:${inode.ino}`).digest('hex').slice(0, 32);
    return new LinuxVaultScopes(resolve('/sys/fs/cgroup', `.${entry.slice(3)}`), root, `${inode.dev}:${inode.ino}`, `peri-vault-${tag}-`);
  }

  private constructor(
    private readonly parent: string,
    private readonly root: string,
    private readonly rootInode: string,
    private readonly prefix: string,
  ) {
    if (process.platform !== 'linux' || realpathSync(parent) !== parent || realpathSync(root) !== root ||
        statfsSync(parent).type !== CGROUP2_MAGIC || process.getuid?.() === 0)
      throw unconfirmed();
    const kernel = readFileSync('/proc/sys/kernel/random/boot_id', 'utf8').trim();
    if (!BOOT_ID.test(kernel) || !readFileSync(join(parent, 'cgroup.procs'), 'utf8').split('\n').includes(String(process.pid)))
      throw unconfirmed();
    this.inode = this.parentIdentity();
    this.assertRoot();
    this.identity = `cgroup2:${kernel}:${this.inode}:${this.prefix}`;
    // 还要能迁移和终止子组；只读挂载或未委派的容器不会通过。
    accessSync(join(parent, 'cgroup.procs'), constants.W_OK);
    const probe = this.create('sbx_00000000000000000000000000000000');
    try {
      accessSync(join(probe, 'cgroup.procs'), constants.W_OK);
      accessSync(join(probe, 'cgroup.kill'), constants.W_OK);
    } finally {
      this.removeEmpty(probe);
    }
  }

  private parentIdentity(): string {
    const entry = lstatSync(this.parent, { bigint: true });
    if (!entry.isDirectory() || entry.uid !== BigInt(process.getuid?.() ?? -1) ||
        (entry.mode & 0o022n) !== 0n) throw unconfirmed();
    return `${entry.dev}:${entry.ino}`;
  }

  private assertParent(): void {
    if (this.parentIdentity() !== this.inode) throw unconfirmed();
  }

  private assertRoot(): void {
    const entry = lstatSync(this.root, { bigint: true });
    if (!entry.isDirectory() || entry.uid !== BigInt(process.getuid?.() ?? -1) ||
        (entry.mode & 0o777n) !== 0o700n || `${entry.dev}:${entry.ino}` !== this.rootInode) throw unconfirmed();
  }

  assertCurrent(): void {
    this.assertParent();
    this.assertRoot();
  }

  assertNewRoot(): void {
    this.assertCurrent();
    // 无范围记录时，不能把同一委派目录中遗留的组当作新根可接管。
    if (readdirSync(this.parent).some((name) => name.startsWith('peri-vault-'))) throw unconfirmed();
  }

  create(sandboxId: string): string {
    this.assertCurrent();
    const name = `${sandboxId}-${randomBytes(16).toString('hex')}`;
    if (!SCOPE_NAME.test(name)) throw unconfirmed();
    const path = join(this.parent, this.prefix + name);
    mkdirSync(path, { mode: 0o700 });
    return path;
  }

  /** rmdir 与入组由内核互斥。迟到的 launcher 不能加入已移除的唯一范围。 */
  removeEmpty(path: string): void {
    this.assertParent();
    if (!lstatSync(path).isDirectory() || !/^populated 0$/m.test(readFileSync(join(path, 'cgroup.events'), 'utf8')))
      throw unconfirmed();
    rmdirSync(path);
  }

  confirmStopped(sandboxId?: string): void {
    this.assertCurrent();
    for (const entry of readdirSync(this.parent, { withFileTypes: true })) {
      if (!entry.name.startsWith(this.prefix)) continue;
      const match = SCOPE_NAME.exec(entry.name.slice(this.prefix.length));
      if (!entry.isDirectory() || match === null) throw unconfirmed();
      if (sandboxId === undefined || match[1] === sandboxId) this.removeEmpty(join(this.parent, entry.name));
    }
  }

  async stop(path: string, timeoutMs: number): Promise<void> {
    this.assertParent();
    if (lstatSync(path, { throwIfNoEntry: false }) === undefined) return;
    try {
      this.removeEmpty(path);
      return;
    } catch {
      // 只终止本 provider 在专用委派范围创建的组，不按 PID 猜测归属。
      const fd = openSync(join(path, 'cgroup.kill'), constants.O_WRONLY | constants.O_NOFOLLOW);
      try { writeFileSync(fd, '1'); } finally { closeSync(fd); }
    }
    const until = Date.now() + timeoutMs;
    while (Date.now() <= until) {
      try {
        this.removeEmpty(path);
        return;
      } catch {
        await new Promise((done) => setTimeout(done, 50));
      }
    }
    throw unconfirmed();
  }
}

// 只用 shell builtin 自行入组，不经可复用 PID 或协商 ACK。入组失败不执行 SRT。
export const JOIN_VAULT_CGROUP = 'printf "%s\\n" "$$" > "$1/cgroup.procs" || exit 125; shift; exec "$@"';
