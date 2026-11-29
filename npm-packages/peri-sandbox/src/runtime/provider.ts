import type { ChildProcessWithoutNullStreams } from 'node:child_process';
import { SandboxError, type SandboxProfile, type SandboxProviderKind } from '../instance/types.js';
import { LinuxProcessGroupProvider } from './linux-process-group-provider.js';
import { MacProvider } from './mac-provider.js';
import { SystemdProvider } from './systemd-provider.js';

export interface ProviderStartOptions {
  sandboxId: string;
  runId: string;
  sandboxesRoot: string;
  sandboxRoot: string;
  workspacePath: string;
  homePath: string;
  policyPath: string;
  profile: SandboxProfile;
  periPath: string;
}

export interface ProviderHandle {
  readonly provider: SandboxProviderKind;
  /** Transient systemd unit; null for process-group providers. */
  readonly unit: string | null;
  readonly process: ChildProcessWithoutNullStreams;
  /** Stop this unit/process group and confirm it exited. */
  stop(): Promise<void>;
}

export interface DoctorOptions {
  sandboxesRoot: string;
  periPath: string;
  periSha256: string;
  unitPrefix: string;
  profiles: Record<string, SandboxProfile>;
  startupTimeoutMs: number;
}

export interface Provider {
  readonly kind: SandboxProviderKind;
  /** Environment check; the full isolation probe runs only when options are supplied. */
  doctor(options?: DoctorOptions): Promise<void>;
  start(options: ProviderStartOptions): Promise<ProviderHandle>;
  /** Return an active residual unit for this sandbox id, if any. */
  findActiveUnit?(sandboxId: string): Promise<string | null>;
  /** Doctor-only diagnostics; never used for automatic cleanup. */
  findResidualUnits?(): Promise<string[]>;
}

export interface ProviderOptions {
  unitPrefix?: string;
  stopTimeoutMs?: number;
  /** `PERI_SANDBOX_PROVIDER` equivalent; defaults to the environment. */
  selection?: string;
}

/**
 * `PERI_SANDBOX_PROVIDER`: `auto` keeps the platform default (macOS →
 * `macos-process-group`, Linux → `systemd-user-unit`). `systemd` and
 * `process-group` are explicit Linux selections; any other value fails
 * instead of guessing.
 */
export function providerFor(platform: NodeJS.Platform = process.platform, options: ProviderOptions = {}): Provider {
  const selection = (options.selection ?? process.env.PERI_SANDBOX_PROVIDER ?? 'auto').trim();
  switch (selection) {
    case 'auto':
      if (platform === 'darwin') return new MacProvider(options);
      if (platform === 'linux') return new SystemdProvider(options);
      throw new SandboxError('unsupported_environment', `Unsupported platform: ${platform}`);
    case 'systemd':
      if (platform !== 'linux')
        throw new SandboxError(
          'unsupported_environment',
          `PERI_SANDBOX_PROVIDER=systemd requires linux, not ${platform}`,
        );
      return new SystemdProvider(options);
    case 'process-group':
      if (platform !== 'linux')
        throw new SandboxError(
          'unsupported_environment',
          `PERI_SANDBOX_PROVIDER=process-group requires linux, not ${platform}`,
        );
      return new LinuxProcessGroupProvider(options);
    default:
      throw new SandboxError(
        'invalid_options',
        `PERI_SANDBOX_PROVIDER must be auto, systemd or process-group: ${selection}`,
      );
  }
}
