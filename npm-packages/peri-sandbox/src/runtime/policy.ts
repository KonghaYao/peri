import { createHash } from 'node:crypto';
import { existsSync, lstatSync, realpathSync, rmSync } from 'node:fs';
import { isIPv4 } from 'node:net';
import { join, relative, resolve, sep } from 'node:path';
import type { SandboxProfile, VaultCredentialSpec } from '../instance/types.js';
import { SandboxError } from '../instance/types.js';
import { VAULT_CA_ROOT } from '../vault/ca-directory.js';
import { assertVaultOptionShape, validateVaultPolicy } from '../vault/credentials.js';
import { srtRuntime } from './srt.js';

const sandboxIdPattern = /^sbx_[a-f0-9]{32}$/;
const vaultDeniedResolvedAddresses = [
  '127.0.0.0/8',
  '::1',
  '169.254.0.0/16',
  'fe80::/10',
  '10.0.0.0/8',
  '172.16.0.0/12',
  '192.168.0.0/16',
  '100.64.0.0/10',
  'fc00::/7',
  'fec0::/10',
];

export function sandboxPath(sandboxesRoot: string, id: string): string {
  if (!sandboxIdPattern.test(id)) throw new SandboxError('conflict', 'invalid sandbox ID');
  return join(sandboxesRoot, id);
}

export function macTmpPath(id: string): string {
  if (!sandboxIdPattern.test(id)) throw new SandboxError('conflict', 'invalid sandbox ID');
  return join('/private/tmp', `peri-${id.slice(4, 20)}`);
}

export function removeMacTmp(id: string): void {
  if (process.platform !== 'darwin') return;
  const tmp = macTmpPath(id);
  const entry = lstatSync(tmp, { throwIfNoEntry: false });
  if (!entry) return;
  if (entry.isSymbolicLink() || !entry.isDirectory() || entry.uid !== process.getuid?.() || entry.mode & 0o077)
    throw new SandboxError('stop_incomplete', `untrusted sandbox tmp: ${tmp}`);
  rmSync(tmp, { recursive: true, force: true });
}

/** Reject symlinks and paths outside the managed root before creating or deleting. */
export function checkDirectory(path: string, root: string): void {
  if (resolve(path) === resolve(root) || !resolve(path).startsWith(resolve(root) + sep))
    throw new SandboxError('conflict', 'path outside managed root');
  let cursor = resolve(path);
  while (cursor !== resolve(root)) {
    if (existsSync(cursor) && lstatSync(cursor).isSymbolicLink())
      throw new SandboxError('conflict', `symlink in managed path: ${cursor}`);
    cursor = resolve(cursor, '..');
  }
  if (existsSync(root) && lstatSync(root).isSymbolicLink()) throw new SandboxError('conflict', 'symlink root');
}

function overlapsManagedRoot(candidate: string, root: string): boolean {
  const left = resolve(candidate),
    right = resolve(root);
  const isInside = (path: string) => path !== '..' && !path.startsWith(`..${sep}`);
  return isInside(relative(left, right)) || isInside(relative(right, left));
}

/**
 * Build the SRT policy for one sandbox.
 *
 * `allowRead` is limited to `profile.runtimeReadPaths`, the SRT package
 * directory, `periPath` itself and workspace/home/tmp; the sandbox root
 * (policy, token, lock, diagnostics) stays unreadable.
 *
 * The Peri binary's parent directory is not added here. `sandbox-exec` needs
 * search permission on the parent to exec `<dir>/peri`, so callers that rely on
 * that layout must request it explicitly:
 * `StartSandboxOptions.allowPeriBinaryDirectory` appends the directory to the
 * effective profile, and direct `policyFor` callers can list it in
 * `profile.runtimeReadPaths`.
 */
export function policyFor(options: {
  sandboxesRoot: string;
  sandboxId: string;
  workspacePath: string;
  homePath: string;
  profile: SandboxProfile;
  periPath: string;
  /**
   * Vault-only policy inputs: credential names/hosts (never values) and the
   * compiled exact `host:443` / `host:8443` egress list. Presence of any
   * credential forces `network.tlsTerminate` so SRT substitutes sentinels
   * only over a verified TLS connection.
   */
  vault?: {
    credentials: readonly VaultCredentialSpec[];
    allowedDomains: readonly string[];
  };
}): { json: string; hash: string } {
  if (options.vault !== undefined) assertVaultOptionShape(options.vault);
  const vaultCredentials = options.vault === undefined ? [] : validateVaultPolicy(options.profile, options.vault);
  const allowedDomains = options.vault === undefined ? options.profile.allowedDomains : options.vault.allowedDomains;
  const approvedAddresses = new Set(vaultCredentials.flatMap((credential) => credential.injectHosts.filter(isIPv4)));
  const root = existsSync(options.sandboxesRoot) ? realpathSync(options.sandboxesRoot) : resolve(options.sandboxesRoot);
  const caRoot = options.vault !== undefined || existsSync(VAULT_CA_ROOT) ? VAULT_CA_ROOT : undefined;
  const tmpPath = process.platform === 'darwin' ? macTmpPath(options.sandboxId) : '/tmp';
  if (caRoot !== undefined) {
    for (const path of [root, options.workspacePath, options.homePath, tmpPath]) {
      const target = existsSync(path) ? realpathSync(path) : path;
      if (overlapsManagedRoot(path, caRoot) || overlapsManagedRoot(target, caRoot))
        throw new SandboxError('vault_provider_unsupported', 'Vault CA tmpfs must not overlap sandbox storage.');
    }
  }
  const reads: string[] = [];
  for (const path of [...options.profile.runtimeReadPaths, srtRuntime().packageRoot, options.periPath]) {
    if (!existsSync(path)) throw new SandboxError('unsupported_environment', `runtime path missing: ${path}`);
    const target = realpathSync(path);
    for (const candidate of [path, target]) {
      if (overlapsManagedRoot(candidate, root))
        throw new SandboxError('unsupported_environment', `runtime path overlaps managed state: ${path}`);
      if (caRoot !== undefined && overlapsManagedRoot(candidate, caRoot))
        throw new SandboxError('vault_provider_unsupported', 'Vault CA tmpfs must not overlap runtime read paths.');
      if (!reads.includes(candidate)) reads.push(candidate);
    }
  }
  const json = JSON.stringify({
    filesystem: {
      denyRead: caRoot === undefined ? ['/'] : ['/', caRoot],
      allowRead: [
        ...reads,
        ...['/dev/null', '/dev/zero', '/dev/urandom', '/dev/random'].filter((path) => existsSync(path)),
        options.workspacePath,
        options.homePath,
        tmpPath,
      ],
      allowWrite: [options.workspacePath, options.homePath, process.platform === 'darwin' ? tmpPath : '/tmp/claude'],
      denyWrite: options.vault !== undefined && process.platform === 'linux' ? ['/sys/fs/cgroup'] : [],
      // git init/clone 需要写 .git/config；hooks 仍受 denyWrite 默认保护。
      allowGitConfig: true,
    },
    network: {
      allowedDomains,
      deniedDomains: [],
      strictAllowlist: true,
      allowAllUnixSockets: false,
      ...(options.vault === undefined
        ? {}
        : {
            deniedResolvedAddresses: vaultDeniedResolvedAddresses,
            // 已校验的注入主机才可授予精确地址例外，仍受快照端口约束。
            vaultApprovedAddresses: allowedDomains.filter((endpoint) => approvedAddresses.has(endpoint.split(':')[0])),
          }),
      // Masked env credentials require TLS termination in SRT; there is no
      // plaintext-injection opt-out in the vault path.
      ...(vaultCredentials.length > 0 ? { tlsTerminate: {} } : {}),
    },
    ...(vaultCredentials.length > 0
      ? {
          credentials: {
            envVars: vaultCredentials.map((credential) => ({
              name: credential.name,
              mode: 'mask',
              injectHosts: [...credential.injectHosts],
            })),
          },
        }
      : {}),
  });
  return { json, hash: createHash('sha256').update(json).digest('hex') };
}
