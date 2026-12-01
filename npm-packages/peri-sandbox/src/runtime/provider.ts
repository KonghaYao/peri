import type { ChildProcessWithoutNullStreams } from 'node:child_process';
import type { Writable } from 'node:stream';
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
  /**
   * Vault-only: bounded start frame written once to the inherited pipe FD. It
   * carries the real values and must never appear in argv, a file, a log, or
   * the spawn environment. `undefined` keeps ordinary sandboxes unchanged.
   */
  credentialFrame?: Uint8Array;
  /**
   * Vault-only: private 0700 directory for SRT's ephemeral CA. The patched SRT
   * writes the CA key there instead of the sandbox-readable TMPDIR.
   */
  vaultCaDir?: string;
  /** 专用空挂载也需要可证明的进程范围。 */
  dedicatedVault?: boolean;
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

export interface VaultScopes {
  readonly identity: string;
  assertCurrent?(): void;
  assertNewRoot?(): void;
  confirmStopped(sandboxId?: string): void;
}

export interface Provider {
  readonly kind: SandboxProviderKind;
  /**
   * Whether real credential values can reach SRT without entering argv or a
   * unit definition. Only the process-group providers qualify; systemd passes
   * its environment through `env -i NAME=value` argv.
   */
  readonly supportsCredentialEnv: boolean;
  /** 只有同一个 provider 对象能持有范围并用它启动专用 sandbox。 */
  vaultScopes?(root: string): VaultScopes | undefined;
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
 * Refuse vault material on a provider that can only carry env through argv.
 * The message is fixed and carries neither names nor values.
 */
export function assertProviderSupportsVault(
  provider: Pick<Provider, 'kind' | 'supportsCredentialEnv'>,
  vault: {
    hasCredentials?: boolean;
    credentialFrame?: Uint8Array;
    vaultCaDir?: string;
  },
): void {
  const hasCredentials = vault.hasCredentials === true || vault.credentialFrame !== undefined;
  if ((hasCredentials || vault.vaultCaDir !== undefined) && !provider.supportsCredentialEnv)
    throw new SandboxError(
      'vault_provider_unsupported',
      `${provider.kind} cannot carry vault credentials or the private CA directory without exposing argv; ` +
        'use the process-group provider.',
    );
}

/**
 * Write the one-shot frame to the SRT parent's inherited pipe FD.
 *
 * The buffer is wiped after the write completes or fails, so the values exist
 * only for the duration of the hand-off on this side.
 */
export function sendVaultFrame(child: ChildProcessWithoutNullStreams, frame: Uint8Array): void {
  // Spawned with `stdio: ['pipe','pipe','pipe','pipe']`, so FD 3 is our
  // writable end; the Node typings only see `Readable | Writable` here.
  const stream = child.stdio[3] as Writable | null | undefined;
  if (
    stream === null ||
    stream === undefined ||
    typeof stream.write !== 'function' ||
    typeof stream.end !== 'function'
  ) {
    frame.fill(0);
    throw new SandboxError('start_failed', 'SRT vault frame channel is unavailable');
  }
  const buffer = Buffer.from(frame.buffer, frame.byteOffset, frame.byteLength);
  let wiped = false;
  const wipe = (): void => {
    if (wiped) return;
    wiped = true;
    buffer.fill(0);
  };
  // A closed/broken pipe means SRT never received the frame; the child will
  // fail closed on an empty read. Swallow the stream error after wiping: the
  // value-free startup failure is reported by the provider/backend instead.
  stream.once('error', wipe);
  stream.once('close', wipe);
  stream.end(buffer, wipe);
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
