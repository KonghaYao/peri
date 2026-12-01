import { createHash, randomBytes } from 'node:crypto';
import { existsSync, lstatSync, realpathSync, statSync } from 'node:fs';
import { basename, dirname, isAbsolute, join, relative, resolve } from 'node:path';
import { z } from 'zod';
import { normalizeVaultHost } from '../vault/credentials.js';
import { SandboxError, type SandboxProfile, type SandboxSettings, type StartSandboxOptions } from './types.js';

export const sandboxIdPattern = /^sbx_[a-f0-9]{32}$/;

const absolute = z
  .string()
  .refine((path) => isAbsolute(path) && resolve(path) === path, 'must be a normalized absolute path');
const domainName = /^(?=.{1,253}$)[a-z0-9]+(?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9]+(?:[a-z0-9-]*[a-z0-9])?)*$/i;
function isVaultDomainPattern(value: string): boolean {
  const [pattern, port, extra] = value.split(':');
  const host = pattern.startsWith('*.') ? pattern.slice(2) : pattern;
  return (
    value === value.trim() &&
    extra === undefined &&
    domainName.test(host) &&
    (port === undefined || (/^[1-9][0-9]{0,4}$/.test(port) && Number(port) <= 65_535))
  );
}
const exactVaultHost = z.string().refine((value) => {
  try {
    normalizeVaultHost(value, 'vaultCredentialHosts entry');
    return true;
  } catch {
    return false;
  }
}, 'must be an exact DNS name or IPv4 address without wildcard, port or scheme');

export const profileSchema = z.strictObject({
  allowedDomains: z.array(z.string().regex(domainName)).default([]),
  runtimeReadPaths: z.array(absolute),
  memoryMax: z.string().regex(/^[1-9]\d*[KMGT]$/),
  tasksMax: z.number().int().positive().safe(),
  cpuQuota: z.string().regex(/^[1-9]\d*%$/),
  vaultCredentialHosts: z
    .array(exactVaultHost)
    .max(64)
    .refine((hosts) => new Set(hosts.map((host) => host.toLowerCase())).size === hosts.length, 'duplicate host')
    .optional(),
});

// Vault 部署规则只作为编译上限；普通 profile 仍只接受域名。
const vaultProfileSchema = profileSchema.extend({
  allowedDomains: z
    .array(z.string().refine(isVaultDomainPattern, 'must be a domain or strict subdomain pattern with an optional port'))
    .default([]),
});

function profilesSchema(profile: typeof profileSchema) {
  return z
    .record(z.string().min(1), profile)
    .refine((profiles) => Object.keys(profiles).length > 0, 'at least one profile required');
}

export const settingsSchema = z.strictObject({
  sandboxesRoot: absolute,
  periPath: absolute,
  periSha256: z.string().regex(/^[a-f0-9]{64}$/),
  defaultProfile: z.string().min(1).optional(),
  unitPrefix: z
    .string()
    .regex(/^[a-z][a-z0-9-]*-$/)
    .optional(),
  profiles: profilesSchema(profileSchema),
  startupTimeoutMs: z.number().int().positive().optional(),
  stopTimeoutMs: z.number().int().positive().optional(),
});

const vaultSettingsSchema = settingsSchema.extend({ profiles: profilesSchema(vaultProfileSchema) });

export const DEFAULT_STARTUP_TIMEOUT_MS = 45_000;
export const DEFAULT_STOP_TIMEOUT_MS = 15_000;
export const DEFAULT_BASH_CALLS = 10_000;
export const DEFAULT_MIN_FREE_BYTES = 1024 * 1024 * 1024;
export const DEFAULT_UNIT_PREFIX = 'peri-sbx-';
export const DEFAULT_PROFILE_NAME = 'workspace-default';

/** Field-level summary of a Zod failure; never includes the rejected values. */
function describeIssues(error: unknown, limit = 8): string {
  if (!(error instanceof z.ZodError)) return '';
  return error.issues
    .slice(0, limit)
    .map((issue) => `${issue.path.length === 0 ? '(root)' : issue.path.join('.')}: ${issue.message}`)
    .join('; ');
}

function invalidOptions(description: string, error: unknown): SandboxError {
  const details = describeIssues(error);
  return new SandboxError('invalid_options', `Invalid ${description}${details.length === 0 ? '' : `: ${details}`}.`, {
    cause: error,
  });
}

export function parseProfile(value: unknown, description = 'profile'): SandboxProfile {
  try {
    return profileSchema.parse(value);
  } catch (error) {
    throw invalidOptions(description, error);
  }
}

export type SettingsProfileMode = 'ordinary' | 'vault' | 'swarm-with-vault';

export function parseSettings(value: unknown, mode: SettingsProfileMode = 'ordinary'): SandboxSettings {
  try {
    if (mode === 'ordinary') return settingsSchema.parse(value);
    const settings = vaultSettingsSchema.parse(value);
    if (mode === 'swarm-with-vault') {
      // 共享设置里的 Vault 上限不能扩张普通 TCP sandbox 的出网策略。
      for (const profile of Object.values(settings.profiles)) {
        profile.allowedDomains = profile.allowedDomains.filter((domain) => domainName.test(domain));
      }
    }
    return settings;
  } catch (error) {
    throw invalidOptions('sandbox settings', error);
  }
}

/**
 * Derive an opaque runtime handle from a caller-chosen `sessionKey`.
 *
 * This names managed state/process/lock only. Adapters must not derive it from a workspace URI:
 * that would turn a runtime resource handle into a second workspace identity.
 */
export function deriveSandboxId(sessionKey: string): string {
  if (sessionKey.trim().length === 0 || Buffer.byteLength(sessionKey) > 1024)
    throw new SandboxError('invalid_options', 'sessionKey must be a non-empty string below 1024 bytes.');
  return `sbx_${createHash('sha256').update(`peri-sandbox-session:${sessionKey}`).digest('hex').slice(0, 32)}`;
}

export function resolveSandboxId(options: Pick<StartSandboxOptions, 'sandboxId' | 'sessionKey'>): string {
  if (options.sandboxId !== undefined) {
    if (!sandboxIdPattern.test(options.sandboxId))
      throw new SandboxError('invalid_options', 'sandboxId must match sbx_[a-f0-9]{32}.');
    return options.sandboxId;
  }
  if (options.sessionKey !== undefined) return deriveSandboxId(options.sessionKey);
  return `sbx_${randomBytes(16).toString('hex')}`;
}

/**
 * Resolve symlinked ancestors without requiring the leaf to exist.
 *
 * SRT compares literal paths; a workspace under `/var/...` must be presented
 * as `/private/var/...` or the sandbox cannot resolve it.
 */
export function canonicalizePath(path: string): string {
  let current = resolve(path);
  const suffix: string[] = [];
  while (!existsSync(current)) {
    const parent = dirname(current);
    if (parent === current) return resolve(path);
    suffix.unshift(basename(current));
    current = parent;
  }
  return join(realpathSync(current), ...suffix);
}

function withinOrEqual(candidate: string, root: string): boolean {
  const rel = relative(root, candidate);
  return rel === '' || (!rel.startsWith('..') && !isAbsolute(rel));
}

/**
 * Resolve an explicit workspace root without joining it under `sandboxesRoot`.
 *
 * The host authorizes the real directory; this only enforces the invariants a
 * sandbox needs: the leaf exists, is private (0700), and neither contains nor
 * lives inside managed sandbox state (policy/token/lock/other workspaces).
 */
export function resolveExplicitWorkspace(workspacePath: string, sandboxesRoot: string): string {
  if (workspacePath === '/' || !isAbsolute(workspacePath) || resolve(workspacePath) !== workspacePath)
    throw new SandboxError('invalid_options', 'workspacePath must be a normalized absolute path.');
  const entry = lstatSync(workspacePath, { throwIfNoEntry: false });
  if (!entry || entry.isSymbolicLink() || !statSync(workspacePath).isDirectory())
    throw new SandboxError('invalid_options', `workspacePath must be an existing real directory: ${workspacePath}`);
  if (entry.mode & 0o077)
    throw new SandboxError('invalid_options', `workspacePath must be private (0700): ${workspacePath}`);
  const canonical = canonicalizePath(workspacePath);
  if (withinOrEqual(canonical, sandboxesRoot) || withinOrEqual(sandboxesRoot, canonical))
    throw new SandboxError('invalid_options', 'workspacePath must not overlap sandboxesRoot.');
  return canonical;
}

export function assertSandboxId(id: string): string {
  if (!sandboxIdPattern.test(id)) throw new SandboxError('invalid_options', 'sandboxId must match sbx_[a-f0-9]{32}.');
  return id;
}

function positive(value: number | undefined, fallback: number, field: string): number {
  if (value === undefined) return fallback;
  if (!Number.isSafeInteger(value) || value <= 0)
    throw new SandboxError('invalid_options', `${field} must be a positive integer.`);
  return value;
}

function nonNegative(value: number | undefined, fallback: number, field: string): number {
  if (value === undefined) return fallback;
  if (!Number.isSafeInteger(value) || value < 0)
    throw new SandboxError('invalid_options', `${field} must be a non-negative integer.`);
  return value;
}

export interface ResolvedSandboxOptions {
  readonly sandboxId: string;
  readonly sandboxesRoot: string;
  readonly sandboxRoot: string;
  readonly workspacePath: string;
  readonly homePath: string;
  readonly profile: SandboxProfile;
  readonly profileName: string;
  readonly periPath: string;
  readonly periSha256: string;
  readonly token: string | undefined;
  readonly tokenFile: string | undefined;
  readonly host: '127.0.0.1' | '::1';
  readonly port: number;
  readonly bashCalls: number;
  readonly startupTimeoutMs: number;
  readonly stopTimeoutMs: number;
  readonly minFreeBytes: number;
  readonly unitPrefix: string;
  readonly signal: AbortSignal | undefined;
}

/**
 * Select the base profile exactly as `startSandbox` does.
 *
 * The `allowPeriBinaryDirectory` opt-in is applied after this in
 * `resolveOptions`, so diagnostics see the settings/profile rule only.
 *
 * Exported so read-only diagnostics share the runtime rule instead of
 * re-implementing `defaultProfile` fallback or unknown-name handling.
 */
export function resolveProfile(
  settings: SandboxSettings,
  options: Pick<StartSandboxOptions, 'profile' | 'profileName'>,
): { profile: SandboxProfile; profileName: string } {
  const name = options.profileName ?? settings.defaultProfile ?? Object.keys(settings.profiles)[0];
  if (name === undefined) throw new SandboxError('invalid_options', 'Sandbox settings define no profile.');
  const selected = settings.profiles[name];
  if (!selected) throw new SandboxError('invalid_options', `Unknown sandbox profile: ${name}.`);
  return { profile: options.profile ? parseProfile(options.profile, 'profile') : selected, profileName: name };
}

/**
 * Normalize caller options against loaded settings.
 *
 * `sandboxId`/`sessionKey` are resolved here; the id names managed state/process/lock for the
 * instance and explicit restarts with the same options. It is a runtime resource handle, never a
 * workspace identity or a lookup/authorization/restore key.
 */
export function resolveOptions(options: StartSandboxOptions, settings: SandboxSettings): ResolvedSandboxOptions {
  const sandboxesRoot = canonicalizePath(options.sandboxesRoot ?? settings.sandboxesRoot);
  const sandboxId = resolveSandboxId(options);
  const sandboxRoot = join(sandboxesRoot, sandboxId);
  const workspacePath =
    options.workspacePath === undefined
      ? join(sandboxRoot, 'workspace')
      : resolveExplicitWorkspace(options.workspacePath, sandboxesRoot);
  const { profile, profileName } = resolveProfile(settings, options);
  const periPath = resolve(options.periPath ?? settings.periPath);
  const effectiveProfile =
    options.allowPeriBinaryDirectory === true
      ? { ...profile, runtimeReadPaths: [...new Set([...profile.runtimeReadPaths, dirname(periPath)])] }
      : profile;

  if (options.token !== undefined && options.tokenFile !== undefined)
    throw new SandboxError('invalid_options', 'token and tokenFile are mutually exclusive.');
  if (options.token !== undefined && verifyToken(options.token) === false)
    throw new SandboxError('invalid_options', 'token must be 16-512 printable characters without whitespace.');

  const host = options.host ?? '127.0.0.1';
  if (host !== '127.0.0.1' && host !== '::1')
    throw new SandboxError('invalid_options', 'host must be 127.0.0.1 or ::1.');

  const port = options.port ?? 0;
  if (!Number.isInteger(port) || port < 0 || port > 65535)
    throw new SandboxError('invalid_options', 'port must be an integer between 0 and 65535.');

  return {
    sandboxId,
    sandboxesRoot,
    sandboxRoot,
    workspacePath,
    homePath: join(sandboxRoot, 'home'),
    profile: effectiveProfile,
    profileName,
    periPath,
    periSha256: options.periSha256 ?? settings.periSha256,
    token: options.token,
    tokenFile: options.tokenFile === undefined ? undefined : canonicalizePath(resolve(options.tokenFile)),
    host,
    port,
    bashCalls: positive(options.bashCalls, DEFAULT_BASH_CALLS, 'bashCalls'),
    startupTimeoutMs: positive(
      options.startupTimeoutMs ?? settings.startupTimeoutMs,
      DEFAULT_STARTUP_TIMEOUT_MS,
      'startupTimeoutMs',
    ),
    stopTimeoutMs: positive(options.stopTimeoutMs ?? settings.stopTimeoutMs, DEFAULT_STOP_TIMEOUT_MS, 'stopTimeoutMs'),
    minFreeBytes: nonNegative(options.minFreeBytes, DEFAULT_MIN_FREE_BYTES, 'minFreeBytes'),
    unitPrefix: settings.unitPrefix ?? DEFAULT_UNIT_PREFIX,
    signal: options.signal,
  };
}

export function verifyToken(token: string): boolean {
  return /^[\x21-\x7e]{16,512}$/.test(token);
}
