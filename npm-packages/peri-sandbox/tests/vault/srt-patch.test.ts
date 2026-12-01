import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { SandboxError } from '../../src/instance/types.js';
import { srtRuntime } from '../../src/runtime/srt.js';
import {
  SRT_VAULT_MANIFEST,
  SRT_VAULT_PATCH_VERSION,
  SRT_VAULT_RUNTIME_VERSION,
  SRT_VAULT_VERSION,
  computeVaultPatchFingerprint,
  srtVaultStatus,
  verifyVaultPatch,
} from '../../src/vault/srt-patch.js';

function errorOf(operation: () => unknown): SandboxError {
  try {
    operation();
  } catch (error) {
    assert.ok(error instanceof SandboxError, 'expected a SandboxError');
    return error;
  }
  assert.fail('expected the operation to fail');
}

interface FakePatch {
  root: string;
  file: string;
  digest: string;
  fingerprint: string;
}

/** Minimal package root that satisfies the manifest contract. */
function writeFakePatch(
  overrides: { version?: string; fingerprint?: string; files?: Record<string, string> } = {},
): FakePatch {
  const root = mkdtempSync(join(tmpdir(), 'peri-srt-patch-'));
  mkdirSync(join(root, 'dist', 'sandbox'), { recursive: true });
  const file = join(root, 'dist', 'sandbox', 'peri-vault-runtime.js');
  const content = 'export const marker = 1;\n';
  writeFileSync(file, content);
  const digest = createHash('sha256').update(content).digest('hex');
  const files = overrides.files ?? { 'dist/sandbox/peri-vault-runtime.js': digest };
  const version = overrides.version ?? SRT_VAULT_VERSION;
  const fingerprint = computeVaultPatchFingerprint({
    version,
    patchVersion: SRT_VAULT_PATCH_VERSION,
    vaultRuntime: SRT_VAULT_RUNTIME_VERSION,
    files,
  });
  writeFileSync(
    join(root, SRT_VAULT_MANIFEST),
    JSON.stringify({
      version,
      patchVersion: SRT_VAULT_PATCH_VERSION,
      vaultRuntime: SRT_VAULT_RUNTIME_VERSION,
      fingerprint: overrides.fingerprint ?? fingerprint,
      files,
    }),
  );
  return { root, file, digest, fingerprint };
}

function withPatch(operation: (patch: FakePatch) => void): void {
  const patch = writeFakePatch();
  try {
    operation(patch);
  } finally {
    rmSync(patch.root, { recursive: true, force: true });
  }
}

test('the installed SRT patch verifies with the reviewed version fields', () => {
  const patch = verifyVaultPatch(srtRuntime().packageRoot);
  assert.equal(patch.version, SRT_VAULT_VERSION);
  assert.equal(patch.patchVersion, SRT_VAULT_PATCH_VERSION);
  assert.equal(patch.vaultRuntime, SRT_VAULT_RUNTIME_VERSION);
  assert.match(patch.fingerprint, /^[a-f0-9]{64}$/);
  const files = Object.keys(patch.files);
  assert.ok(files.length >= 6, `expected at least 6 patched files, got ${files.length}`);
  for (const name of [
    'dist/sandbox/peri-vault-runtime.js',
    'dist/sandbox/credential-mask-env.js',
    'dist/sandbox/mitm-ca.js',
    'dist/sandbox/sandbox-config.js',
    'dist/sandbox/resolved-address-guard.js',
    'dist/sandbox/sandbox-manager.js',
    'dist/sandbox/http-proxy.js',
    'dist/sandbox/tls-terminate-proxy.js',
  ])
    assert.ok(files.includes(name), `patch manifest is missing ${name}`);
});

test('a fake package root verifies, then any changed byte is a mismatch', () => {
  withPatch((patch) => {
    assert.equal(verifyVaultPatch(patch.root).fingerprint, patch.fingerprint);
    writeFileSync(patch.file, 'export const marker = 2;\n');
    assert.equal(errorOf(() => verifyVaultPatch(patch.root)).code, 'vault_patch_mismatch');
  });
});

test('a missing manifest or a missing patched file fails closed', () => {
  const empty = mkdtempSync(join(tmpdir(), 'peri-srt-missing-'));
  try {
    assert.equal(errorOf(() => verifyVaultPatch(empty)).code, 'vault_patch_missing');
  } finally {
    rmSync(empty, { recursive: true, force: true });
  }
  withPatch((patch) => {
    rmSync(patch.file);
    assert.equal(errorOf(() => verifyVaultPatch(patch.root)).code, 'vault_patch_mismatch');
  });
});

test('a different SRT version, patch version or aggregate fingerprint is refused', () => {
  const wrongVersion = writeFakePatch({ version: '0.0.80' });
  try {
    assert.equal(errorOf(() => verifyVaultPatch(wrongVersion.root)).code, 'vault_patch_mismatch');
  } finally {
    rmSync(wrongVersion.root, { recursive: true, force: true });
  }
  const wrongFingerprint = writeFakePatch({ fingerprint: 'f'.repeat(64) });
  try {
    assert.equal(errorOf(() => verifyVaultPatch(wrongFingerprint.root)).code, 'vault_patch_mismatch');
  } finally {
    rmSync(wrongFingerprint.root, { recursive: true, force: true });
  }
  const missingFile = writeFakePatch({ files: { 'dist/sandbox/missing.js': 'a'.repeat(64) } });
  try {
    assert.equal(errorOf(() => verifyVaultPatch(missingFile.root)).code, 'vault_patch_mismatch');
  } finally {
    rmSync(missingFile.root, { recursive: true, force: true });
  }
});

test('manifest file paths cannot escape the package root', () => {
  const escape = writeFakePatch({ files: { '../outside.js': 'a'.repeat(64) } });
  try {
    assert.equal(errorOf(() => verifyVaultPatch(escape.root)).code, 'vault_patch_mismatch');
  } finally {
    rmSync(escape.root, { recursive: true, force: true });
  }
  const absolute = writeFakePatch({ files: { '/etc/passwd': 'a'.repeat(64) } });
  try {
    assert.equal(errorOf(() => verifyVaultPatch(absolute.root)).code, 'vault_patch_mismatch');
  } finally {
    rmSync(absolute.root, { recursive: true, force: true });
  }
});

test('the fingerprint is independent of file order and covers version fields', () => {
  const left = computeVaultPatchFingerprint({
    version: SRT_VAULT_VERSION,
    patchVersion: SRT_VAULT_PATCH_VERSION,
    vaultRuntime: SRT_VAULT_RUNTIME_VERSION,
    files: { 'b.js': 'b'.repeat(64), 'a.js': 'a'.repeat(64) },
  });
  const right = computeVaultPatchFingerprint({
    version: SRT_VAULT_VERSION,
    patchVersion: SRT_VAULT_PATCH_VERSION,
    vaultRuntime: SRT_VAULT_RUNTIME_VERSION,
    files: { 'a.js': 'a'.repeat(64), 'b.js': 'b'.repeat(64) },
  });
  assert.equal(left, right);
  assert.notEqual(
    left,
    computeVaultPatchFingerprint({
      version: SRT_VAULT_VERSION,
      patchVersion: SRT_VAULT_PATCH_VERSION + 1,
      vaultRuntime: SRT_VAULT_RUNTIME_VERSION,
      files: { 'a.js': 'a'.repeat(64), 'b.js': 'b'.repeat(64) },
    }),
  );
});

test('srtVaultStatus reports fixed reasons without paths or digests on failure', () => {
  const status = srtVaultStatus(srtRuntime().packageRoot);
  assert.equal(status.available, true);
  assert.equal(status.reason, 'ok');
  assert.match(status.fingerprint ?? '', /^[a-f0-9]{64}$/);
  const missing = mkdtempSync(join(tmpdir(), 'peri-srt-status-'));
  try {
    const refused = srtVaultStatus(missing);
    assert.equal(refused.available, false);
    assert.equal(refused.reason, 'patch_missing');
    assert.equal(refused.version, null);
    assert.equal(refused.fingerprint, null);
  } finally {
    rmSync(missing, { recursive: true, force: true });
  }
});
