import assert from 'node:assert/strict';
import { chmodSync, chownSync, existsSync, mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { createVaultCaRun, removeStoppedVaultCaRuns, requireVaultCaRoot } from '../../src/vault/ca-directory.js';

function fixture() {
  const base = realpathSync(mkdtempSync(join(tmpdir(), 'peri-vault-mount-')));
  const mount = join(base, 'ca');
  mkdirSync(mount, { mode: 0o700 });
  // macOS 新目录可继承父目录的组；夹具应模拟 Compose 显式设定的 uid/gid。
  const uid = process.getuid?.();
  const gid = process.getgid?.();
  assert.ok(uid !== undefined && gid !== undefined);
  chownSync(mount, uid, gid);
  return { base, mount };
}

const unsupported = { code: 'vault_provider_unsupported' };

test('CA 根只接受权限正确且实际挂载的专用 Linux tmpfs', (t) => {
  const { base, mount } = fixture();
  t.after(() => rmSync(base, { recursive: true, force: true }));
  const mountLine = `30 29 0:41 / ${mount} rw,nosuid,nodev,noexec - tmpfs tmpfs rw`;
  const linux = {
    platform: 'linux' as const,
    filesystemType: (_path: string) => 0x01021994,
    mountInfo: () => mountLine,
  };

  assert.equal(requireVaultCaRoot(mount, linux), mount);
  assert.throws(() => requireVaultCaRoot(mount, { ...linux, platform: 'darwin' }), unsupported);
  assert.throws(() => requireVaultCaRoot(mount, { ...linux, filesystemType: () => 0xef53 }), unsupported);
  assert.throws(() => requireVaultCaRoot(mount, { ...linux, mountInfo: () => '' }), unsupported);
  assert.throws(
    () => requireVaultCaRoot(mount, { ...linux, mountInfo: () => mountLine.replace(',nodev', '') }),
    unsupported,
  );
  assert.throws(
    () => requireVaultCaRoot(mount, { ...linux, mountInfo: () => mountLine.replace('0:41 / ', '0:41 /subdir ') }),
    unsupported,
  );
  assert.throws(() => requireVaultCaRoot(join(base, 'missing'), linux), unsupported);

  const child = join(mount, 'child');
  mkdirSync(child, { mode: 0o700 });
  assert.throws(() => requireVaultCaRoot(child, linux), unsupported);
  const link = join(base, 'link');
  symlinkSync(mount, link);
  assert.throws(
    () => requireVaultCaRoot(link, { ...linux, mountInfo: () => mountLine.replace(mount, link) }),
    unsupported,
  );
  chmodSync(mount, 0o750);
  assert.throws(() => requireVaultCaRoot(mount, linux), unsupported);
});

test('确认旧 boot 停止后只清理对应 sandbox root 的 CA run 目录', (t) => {
  const { base, mount } = fixture();
  t.after(() => rmSync(base, { recursive: true, force: true }));
  const root = join(base, 'sandboxes');
  const oldRun = createVaultCaRun(mount, root, `run_${'a'.repeat(24)}`);
  const otherRun = createVaultCaRun(mount, join(base, 'other-sandboxes'), `run_${'b'.repeat(24)}`);
  assert.equal(dirname(oldRun), mount);
  assert.equal(existsSync(oldRun), true);
  removeStoppedVaultCaRuns(mount, root);
  assert.equal(existsSync(oldRun), false);
  assert.equal(existsSync(otherRun), true);
});
