/**
 * Reviewed SRT vault patch boundary.
 *
 * 补丁脚本 (`scripts/patch-srt-vault.mjs`) 将固定版本 SRT 的补丁文件摘要记录在
 * `peri-vault-patch.json`。启动时重算各文件和聚合指纹，缺清单、版本不符或文件变动时拒绝启动。
 */
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, statSync } from 'node:fs';
import { isAbsolute, join, normalize } from 'node:path';
import { srtRuntime } from '../runtime/srt.js';
import { SandboxError } from '../instance/types.js';

export const SRT_VAULT_VERSION = '0.0.81';
export const SRT_VAULT_PATCH_VERSION = 2;
export const SRT_VAULT_RUNTIME_VERSION = 1;
export const SRT_VAULT_MANIFEST = 'peri-vault-patch.json';

export interface SrtVaultPatch {
  readonly version: string;
  readonly patchVersion: number;
  readonly vaultRuntime: number;
  readonly fingerprint: string;
  readonly files: Readonly<Record<string, string>>;
}

export type SrtVaultUnavailableReason = 'patch_missing' | 'patch_mismatch' | 'unsupported_environment';

export interface SrtVaultStatus {
  readonly available: boolean;
  readonly reason: 'ok' | SrtVaultUnavailableReason;
  readonly version: string | null;
  readonly fingerprint: string | null;
}

function sha256(data: Buffer | string): string {
  return createHash('sha256').update(data).digest('hex');
}

/** Canonical fingerprint: sorted relative paths + reviewed version fields. */
export function computeVaultPatchFingerprint(input: {
  version: string;
  patchVersion: number;
  vaultRuntime: number;
  files: Readonly<Record<string, string>>;
}): string {
  const files: Record<string, string> = {};
  for (const name of Object.keys(input.files).sort()) {
    files[name] = input.files[name] ?? '';
  }
  return sha256(
    JSON.stringify({
      version: input.version,
      patchVersion: input.patchVersion,
      vaultRuntime: input.vaultRuntime,
      files,
    }),
  );
}

function patchMissing(detail: string): SandboxError {
  return new SandboxError('vault_patch_missing', `reviewed SRT vault patch is unavailable: ${detail}.`);
}

function patchMismatch(detail: string): SandboxError {
  return new SandboxError('vault_patch_mismatch', `SRT vault patch verification failed: ${detail}.`);
}

function safeRelativePath(name: string): boolean {
  if (name.length === 0 || isAbsolute(name)) return false;
  const normalized = normalize(name);
  return normalized === name && !normalized.startsWith('..');
}

/**
 * Read and verify the manifest and every recorded file.
 *
 * Exposed with an explicit `packageRoot` so tests can exercise missing and
 * tampered installs without touching the locked dependency.
 */
export function verifyVaultPatch(packageRoot: string, expectedVersion = SRT_VAULT_VERSION): SrtVaultPatch {
  const manifestPath = join(packageRoot, SRT_VAULT_MANIFEST);
  if (!existsSync(manifestPath)) throw patchMissing('manifest missing');
  let manifest: unknown;
  try {
    manifest = JSON.parse(readFileSync(manifestPath, 'utf8'));
  } catch {
    throw patchMismatch('manifest is unreadable');
  }
  if (manifest === null || typeof manifest !== 'object' || Array.isArray(manifest))
    throw patchMismatch('manifest is not an object');
  const record = manifest as Record<string, unknown>;
  if (
    record.version !== expectedVersion ||
    record.patchVersion !== SRT_VAULT_PATCH_VERSION ||
    record.vaultRuntime !== SRT_VAULT_RUNTIME_VERSION
  )
    throw patchMismatch('manifest version fields differ from the reviewed patch');
  if (record.files === null || typeof record.files !== 'object' || Array.isArray(record.files))
    throw patchMismatch('manifest file list is invalid');
  const files: Record<string, string> = {};
  for (const [name, digest] of Object.entries(record.files as Record<string, unknown>)) {
    if (!safeRelativePath(name) || typeof digest !== 'string' || !/^[a-f0-9]{64}$/.test(digest))
      throw patchMismatch('manifest file entry is invalid');
    const path = join(packageRoot, name);
    if (!existsSync(path) || !statSync(path).isFile()) throw patchMismatch(`patched file is missing: ${name}`);
    const actual = sha256(readFileSync(path));
    if (actual !== digest) throw patchMismatch(`patched file changed: ${name}`);
    files[name] = actual;
  }
  const fingerprint = computeVaultPatchFingerprint({
    version: expectedVersion,
    patchVersion: SRT_VAULT_PATCH_VERSION,
    vaultRuntime: SRT_VAULT_RUNTIME_VERSION,
    files,
  });
  if (record.fingerprint !== fingerprint) throw patchMismatch('aggregate fingerprint differs');
  return {
    version: expectedVersion,
    patchVersion: SRT_VAULT_PATCH_VERSION,
    vaultRuntime: SRT_VAULT_RUNTIME_VERSION,
    fingerprint,
    files,
  };
}

/** Verify the installed SRT used by this process; throws a fixed error. */
export function ensureSrtVaultPatch(): SrtVaultPatch {
  let root: string;
  try {
    root = srtRuntime().packageRoot;
  } catch (error) {
    throw new SandboxError(
      'vault_patch_missing',
      'reviewed SRT vault patch is unavailable: sandbox runtime 0.0.81 is not installed.',
      { cause: error },
    );
  }
  return verifyVaultPatch(root);
}

/** Non-throwing probe used by the vault runtime facade and the UDS handshake. */
export function srtVaultStatus(packageRoot?: string): SrtVaultStatus {
  try {
    const root = packageRoot ?? srtRuntime().packageRoot;
    const patch = verifyVaultPatch(root);
    return { available: true, reason: 'ok', version: patch.version, fingerprint: patch.fingerprint };
  } catch (error) {
    if (error instanceof SandboxError && error.code === 'vault_patch_mismatch')
      return { available: false, reason: 'patch_mismatch', version: null, fingerprint: null };
    if (error instanceof SandboxError && error.code === 'vault_patch_missing')
      return { available: false, reason: 'patch_missing', version: null, fingerprint: null };
    return { available: false, reason: 'unsupported_environment', version: null, fingerprint: null };
  }
}
