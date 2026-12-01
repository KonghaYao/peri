import { closeSync, fsyncSync, lstatSync, openSync, readFileSync } from 'node:fs';
import { basename, dirname, join } from 'node:path';
import { assertSandboxStopped } from '../instance/workspace.js';
import type { VaultScopes } from '../runtime/provider.js';
import { writeAtomic } from '../swarm/bindings.js';
import type { VaultReservations } from './reservations.js';
import { fail } from './runtime-errors.js';

export function syncVaultRoot(root: string): void {
  const fd = openSync(root, 'r');
  try {
    fsyncSync(fd);
  } finally {
    closeSync(fd);
  }
}

export type VaultBootProof = (root: string, reservations: VaultReservations) => boolean;

/** 持久记录范围身份，不记录停止回执；每个 Bun 启动都重查真实范围。 */
export function providerBootProof(scopes: VaultScopes | undefined): VaultBootProof {
  return (root, reservations) => {
    if (scopes === undefined) return false;
    try {
      const path = join(root, 'vault-scope');
      const expected = `${scopes.identity}\n`;
      const file = lstatSync(path, { throwIfNoEntry: false });
      if (file === undefined) {
        // 遗留预留没有可信的完整范围；旧 kernel 标记也不是该证明。
        if (reservations.hasJournal || lstatSync(join(root, 'vault-kernel-boot'), { throwIfNoEntry: false }) !== undefined)
          return false;
        scopes.assertNewRoot?.();
        scopes.confirmStopped();
        writeAtomic(path, expected);
        // 首次受理前必须有两份身份元数据。有范围但没有日志时不能猜测为新部署。
        reservations.initialize();
      } else {
        if (!reservations.hasJournal || !file.isFile() || (file.mode & 0o777) !== 0o600 ||
            file.uid !== process.getuid?.() || file.size !== Buffer.byteLength(expected) ||
            readFileSync(path, 'utf8') !== expected) return false;
        scopes.confirmStopped();
      }
      syncVaultRoot(root);
      return true;
    } catch {
      return false;
    }
  };
}

export function requireVaultBootProof(confirmed: boolean): void {
  if (!confirmed) fail(503, 'vault_stop_unconfirmed', 'the provider did not confirm the previous Vault boot stopped.');
}

export function assertStopped(workspacePath: string, requireNew = false, scopes?: VaultScopes): void {
  try {
    const root = dirname(workspacePath);
    if (requireNew && lstatSync(root, { throwIfNoEntry: false }) !== undefined) throw new Error();
    if (scopes !== undefined) scopes.confirmStopped(basename(root));
    else assertSandboxStopped(root);
  } catch {
    fail(503, 'vault_stop_unconfirmed', 'dedicated sandbox stop was not confirmed.');
  }
}
