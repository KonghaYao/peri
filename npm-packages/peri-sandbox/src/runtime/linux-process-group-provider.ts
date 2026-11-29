import { spawn } from 'node:child_process';
import { accessSync, constants, mkdirSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { SandboxError } from '../instance/types.js';
import { verifyPeriRuntime } from '../instance/settings.js';
import { makeDirectories } from '../instance/workspace.js';
import { verifySeccompHelper } from './doctor.js';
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

/** Field 5 (pgrp) and field 22 (start time) of `/proc/<pid>/stat`. */
function processStat(pid: number): { pgrp: number; started: string } | null {
  try {
    const stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
    const close = stat.lastIndexOf(')');
    if (close < 0) return null;
    const fields = stat.slice(close + 2).split(' ');
    const pgrp = Number(fields[2]);
    const started = fields[19];
    if (!Number.isSafeInteger(pgrp) || pgrp < 1 || started === undefined) return null;
    return { pgrp, started };
  } catch {
    return null;
  }
}

/** A live process with its raw argv; used to confirm the owned group leader. */
function processInfo(pid: number): { started: string; argv: string[] } | null {
  const stat = processStat(pid);
  if (stat === null) return null;
  try {
    const argv = readFileSync(`/proc/${pid}/cmdline`, 'utf8').split('\0').filter(Boolean);
    return { started: stat.started, argv };
  } catch {
    return null;
  }
}

export function linuxProcessGroupSpawnOptions(options: ProviderStartOptions) {
  const tmp = join(options.homePath, 'tmp');
  return {
    detached: true,
    stdio: ['pipe', 'pipe', 'pipe'] as ['pipe', 'pipe', 'pipe'],
    cwd: options.sandboxRoot,
    env: {
      PATH: linuxPath(),
      HOME: options.homePath,
      XDG_CONFIG_HOME: join(options.homePath, '.config'),
      TMPDIR: tmp,
      CLAUDE_CODE_TMPDIR: join(tmp, 'claude'),
      GIT_TEMPLATE_DIR: join(options.homePath, '.git-template'),
      LANG: 'C.UTF-8',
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
  private readonly stopTimeoutMs: number;

  constructor(options: ProviderOptions = {}) {
    this.stopTimeoutMs = options.stopTimeoutMs ?? DEFAULT_STOP_TIMEOUT_MS;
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
    await this.doctor();
    makeDirectories(options.sandboxesRoot, options.sandboxId);
    const tmp = join(options.homePath, 'tmp');
    mkdirSync(tmp, { recursive: true, mode: 0o700 });
    mkdirSync(join(tmp, 'claude'), { recursive: true, mode: 0o700 });
    const child = spawn(process.execPath, linuxProcessGroupArgs(options), linuxProcessGroupSpawnOptions(options));
    if (!child.pid) throw new SandboxError('start_failed', 'failed to spawn SRT');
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
    let entries: string[];
    try {
      entries = readdirSync('/proc');
    } catch (error) {
      throw new SandboxError('stop_incomplete', 'cannot inspect Linux process groups', { cause: error });
    }
    return entries.some((entry) => /^\d+$/.test(entry) && processStat(Number(entry))?.pgrp === pid);
  }

  private started(pid: number): string {
    return processInfo(pid)?.started ?? '';
  }

  private confirmLeader(pid: number, started: string, options: ProviderStartOptions): void {
    const info = processInfo(pid);
    if (
      !started ||
      info === null ||
      info.started !== started ||
      !info.argv.includes(srtRuntime().cli) ||
      !info.argv.includes(options.policyPath)
    )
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
