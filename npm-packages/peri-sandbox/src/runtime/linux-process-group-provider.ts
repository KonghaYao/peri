import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { accessSync, constants, mkdirSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { SandboxError } from '../instance/types.js';
import { verifyPeriRuntime } from '../instance/settings.js';
import { makeDirectories } from '../instance/workspace.js';
import { verifySeccompHelper } from './doctor.js';
import { JOIN_VAULT_CGROUP, LinuxVaultScopes } from './linux-vault-scope.js';
import { sendVaultFrame } from './provider.js';
import { srtRuntime } from './srt.js';
import type { DoctorOptions, Provider, ProviderHandle, ProviderOptions, ProviderStartOptions } from './provider.js';

const DEFAULT_STOP_TIMEOUT_MS = 15_000;

/**
 * Fixed PATH for the SRT child. The same list is used by `doctor`, so a
 * binary that resolves here also resolves at start time. No host environment
 * is inherited: the container/gateway credentials stay out of the sandbox.
 */
function linuxPath(): string {
  return [
    dirname(process.execPath),
    '/usr/local/bin',
    '/usr/bin',
    '/bin',
    '/usr/local/sbin',
    '/usr/sbin',
    '/sbin',
  ].join(':');
}

function executableOnPath(name: string): string | null {
  for (const directory of linuxPath().split(':')) {
    if (!directory) continue;
    const candidate = join(directory, name);
    try {
      accessSync(candidate, constants.X_OK);
      return candidate;
    } catch {
      // Try the next PATH entry.
    }
  }
  return null;
}

const DEFAULT_PROC_ROOT = '/proc';

/** Field 3 (state), 5 (pgrp) and 22 (start time) of `/proc/<pid>/stat`. */
function processStat(
  pid: number,
  procRoot = DEFAULT_PROC_ROOT,
): { state: string; pgrp: number; started: string } | null {
  try {
    const stat = readFileSync(`${procRoot}/${pid}/stat`, 'utf8');
    const close = stat.lastIndexOf(')');
    if (close < 0) return null;
    const fields = stat.slice(close + 2).split(' ');
    const state = fields[0];
    const pgrp = Number(fields[2]);
    const started = fields[19];
    if (!state || !Number.isSafeInteger(pgrp) || pgrp < 1 || started === undefined) return null;
    return { state, pgrp, started };
  } catch {
    return null;
  }
}

/** `Z` (zombie) and `X` (dead) are not running, so they do not keep a group alive. */
function liveState(state: string): boolean {
  return state !== 'Z' && state !== 'X';
}

/**
 * True when the group still has a running member. A leader that exited but has
 * not been reaped yet is a zombie: it must not make `stop` wait or refuse,
 * otherwise a failed start keeps the sandbox lock forever.
 */
export function liveProcessGroupMember(procRoot: string, pid: number): boolean {
  let entries: string[];
  try {
    entries = readdirSync(procRoot);
  } catch (error) {
    throw new SandboxError('stop_incomplete', 'cannot inspect Linux process groups', { cause: error });
  }
  return entries.some((entry) => {
    if (!/^\d+$/.test(entry)) return false;
    const stat = processStat(Number(entry), procRoot);
    return stat !== null && stat.pgrp === pid && liveState(stat.state);
  });
}

/** A live process with its raw argv; used to confirm the owned group leader. */
function processArgv(pid: number, procRoot = DEFAULT_PROC_ROOT): string[] | null {
  try {
    return readFileSync(`${procRoot}/${pid}/cmdline`, 'utf8').split('\0').filter(Boolean);
  } catch {
    return null;
  }
}

/**
 * Decide whether a process-group id still belongs to the SRT leader we spawned.
 *
 * `owned`: the live leader still runs SRT with our policy file. `exited`: the
 * leader is gone or a zombie; a non-empty group keeps its id allocated, and a
 * zombie still matches the captured start time, so the group remains ours.
 * `foreign`: the pid was reused or now runs something else; its group must not
 * be signalled.
 */
export function groupLeaderOwnership(
  pid: number,
  started: string,
  expected: { cli: string; policyPath: string },
  procRoot = DEFAULT_PROC_ROOT,
): 'owned' | 'exited' | 'foreign' {
  // Read argv before the stat fields: a leader that exits in between is then
  // still classified from its real argv, and the start time decides whether the
  // pid still belongs to our child.
  const argv = processArgv(pid, procRoot);
  const stat = processStat(pid, procRoot);
  if (stat === null) return 'exited';
  if (!started || stat.started !== started) return 'foreign';
  if (!liveState(stat.state)) return 'exited';
  if (argv === null) return 'foreign';
  return argv.includes(expected.cli) && argv.includes(expected.policyPath) ? 'owned' : 'foreign';
}

export function linuxProcessGroupSpawnOptions(options: ProviderStartOptions) {
  const tmp = join(options.homePath, 'tmp');
  return {
    detached: true,
    stdio: ['pipe', 'pipe', 'pipe', 'pipe'] as ['pipe', 'pipe', 'pipe', 'pipe'],
    cwd: options.sandboxRoot,
    env: {
      PATH: linuxPath(),
      HOME: options.homePath,
      XDG_CONFIG_HOME: join(options.homePath, '.config'),
      TMPDIR: tmp,
      CLAUDE_CODE_TMPDIR: join(tmp, 'claude'),
      GIT_TEMPLATE_DIR: join(options.homePath, '.git-template'),
      LANG: 'C.UTF-8',
      ...(options.vaultCaDir === undefined
        ? {}
        : {
            PERI_VAULT_CA_DIR: options.vaultCaDir,
            PERI_VAULT_STRICT_ENV: '1',
            ...(options.credentialFrame === undefined ? {} : { PERI_VAULT_ENV_FD: '3' }),
          }),
    },
  };
}

export function linuxProcessGroupArgs(options: ProviderStartOptions): string[] {
  return [
    srtRuntime().cli,
    '--settings',
    options.policyPath,
    '--',
    options.periPath,
    'mcp-start',
    'peri',
    '--capability',
    'workspace',
    '--stdio',
    '--confine-to-workspace',
    '--workspace',
    options.workspacePath,
  ];
}

/**
 * Linux container provider: SRT CLI in a detached process group.
 *
 * Unlike `systemd-user-unit` this needs no user manager or cgroup
 * delegation, which is what makes it usable inside a normal container.
 * Resource limits (`MemoryMax`/`TasksMax`/`CPUQuota`) are not applied.
 */
export class LinuxProcessGroupProvider implements Provider {
  readonly kind = 'linux-process-group' as const;
  readonly supportsCredentialEnv = true;
  private readonly stopTimeoutMs: number;

  constructor(options: ProviderOptions = {}) {
    this.stopTimeoutMs = options.stopTimeoutMs ?? DEFAULT_STOP_TIMEOUT_MS;
  }

  private vaultScope?: LinuxVaultScopes;

  vaultScopes(root: string): LinuxVaultScopes | undefined {
    try {
      return this.vaultScope ??= LinuxVaultScopes.forCurrentProcess(root);
    } catch {
      return undefined;
    }
  }

  async doctor(options?: DoctorOptions): Promise<void> {
    if (process.platform !== 'linux' || process.getuid?.() === 0)
      throw new SandboxError('unsupported_environment', 'requires an unprivileged Linux account');
    srtRuntime();
    verifySeccompHelper();
    for (const name of ['bwrap', 'socat', 'bash'])
      if (executableOnPath(name) === null)
        throw new SandboxError('unsupported_environment', `required Linux sandbox executable unavailable: ${name}`);
    if (options) verifyPeriRuntime(options.periPath, options.periSha256);
  }

  async start(options: ProviderStartOptions): Promise<ProviderHandle> {
    if (process.platform !== 'linux')
      throw new SandboxError('unsupported_environment', 'Linux process-group provider requires linux');
    const dedicated = options.dedicatedVault || options.credentialFrame !== undefined || options.vaultCaDir !== undefined;
    const scopes = dedicated ? this.vaultScope : undefined;
    if (dedicated && scopes === undefined)
      throw new SandboxError('vault_provider_unsupported', 'Vault 需要已验证的 Linux cgroup2 范围。');
    await this.doctor();
    makeDirectories(options.sandboxesRoot, options.sandboxId);
    const tmp = join(options.homePath, 'tmp');
    mkdirSync(tmp, { recursive: true, mode: 0o700 });
    mkdirSync(join(tmp, 'claude'), { recursive: true, mode: 0o700 });
    const args = linuxProcessGroupArgs(options);
    const scope = scopes?.create(options.sandboxId);
    let child: ChildProcessWithoutNullStreams;
    const argv = scope === undefined ? args : ['-c', JOIN_VAULT_CGROUP, 'peri-vault', scope, process.execPath, ...args];
    const spawnFailed = async (error: unknown): Promise<never> => {
      options.credentialFrame?.fill(0);
      if (scope !== undefined) {
        try { await scopes!.stop(scope, this.stopTimeoutMs); }
        catch { throw new SandboxError('stop_incomplete', '专用 Vault 启动清理未确认。'); }
      }
      throw error;
    };
    try {
      child = spawn(scope === undefined ? process.execPath : '/bin/sh', argv, linuxProcessGroupSpawnOptions(options)) as ChildProcessWithoutNullStreams;
    } catch (error) {
      return spawnFailed(error);
    }
    if (!child.pid) {
      child.once('error', () => undefined);
      return spawnFailed(new SandboxError('start_failed', 'failed to spawn SRT'));
    }
    if (options.credentialFrame !== undefined) {
      try {
        sendVaultFrame(child, options.credentialFrame);
      } catch (error) {
        if (scope !== undefined) return spawnFailed(error);
        // The ordinary child exists but never received the frame.
        child.kill('SIGKILL');
        throw error;
      }
    }
    if (scope !== undefined && scopes !== undefined) {
      return { provider: this.kind, unit: null, process: child, stop: () => scopes.stop(scope, this.stopTimeoutMs) };
    }
    const pid = child.pid;
    const started = this.started(pid);
    return {
      provider: this.kind,
      unit: null,
      process: child,
      stop: () => this.stop(pid, started, options),
    };
  }

  private groupAlive(pid: number): boolean {
    return liveProcessGroupMember(DEFAULT_PROC_ROOT, pid);
  }

  private started(pid: number): string {
    return processStat(pid)?.started ?? '';
  }

  private confirmLeader(pid: number, started: string, options: ProviderStartOptions): void {
    const ownership = groupLeaderOwnership(pid, started, {
      cli: srtRuntime().cli,
      policyPath: options.policyPath,
    });
    if (ownership === 'foreign')
      throw new SandboxError('stop_incomplete', `cannot confirm owned Linux process group: ${pid}`);
  }

  private async stop(pid: number, started: string, options: ProviderStartOptions): Promise<void> {
    if (!Number.isSafeInteger(pid) || pid < 2) throw new SandboxError('stop_incomplete', 'invalid process group');
    for (const signal of ['SIGTERM', 'SIGKILL'] as const) {
      if (!this.groupAlive(pid)) return;
      this.confirmLeader(pid, started, options);
      try {
        process.kill(-pid, signal);
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== 'ESRCH' && this.groupAlive(pid))
          throw new SandboxError('stop_incomplete', String(error), { cause: error });
      }
      const until = Date.now() + this.stopTimeoutMs;
      while (Date.now() < until) {
        if (!this.groupAlive(pid)) return;
        await new Promise((resolve) => setTimeout(resolve, 100));
      }
    }
    throw new SandboxError('stop_incomplete', `could not confirm stopped process group: ${pid}`);
  }
}
