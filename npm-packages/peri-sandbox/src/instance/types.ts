/** Lifecycle states of one in-process sandbox instance. */
export type SandboxState = 'starting' | 'ready' | 'stopping' | 'stopped' | 'failed' | 'closed';

/** Stable error codes exposed by the single-instance API. */
export type SandboxErrorCode =
  | 'unsupported_environment'
  | 'invalid_options'
  | 'token_unreadable'
  | 'conflict'
  | 'start_failed'
  | 'start_cancelled'
  | 'stop_incomplete'
  | 'backend_exited'
  | 'delete_incomplete'
  | 'limit_exceeded'
  | 'closed'
  /** Vault plan (names/hosts/domains) failed validation. Never carries a value. */
  | 'vault_plan_invalid'
  /** The selected provider cannot carry credentials without exposing them. */
  | 'vault_provider_unsupported'
  /** The reviewed SRT vault patch manifest is absent. */
  | 'vault_patch_missing'
  /** Patched SRT files or the recorded fingerprint differ from the manifest. */
  | 'vault_patch_mismatch'
  /** A declared credential has no value in the owner-provided material. */
  | 'credential_unavailable';

/** Failure raised by the single-instance sandbox API. */
export class SandboxError extends Error {
  readonly code: SandboxErrorCode;

  constructor(code: SandboxErrorCode, message: string, options?: { cause?: unknown }) {
    super(message, options);
    this.name = 'SandboxError';
    this.code = code;
  }
}

export interface SandboxProfile {
  allowedDomains: string[];
  runtimeReadPaths: string[];
  /** Linux cgroup memory limit, e.g. "1G". */
  memoryMax: string;
  /** Linux pids limit. */
  tasksMax: number;
  /** Linux CPU quota, e.g. "100%". */
  cpuQuota: string;
  /**
   * Exact destination hosts this deployment approves for vault credential
   * injection. Defaults to none: a profile without this list can still host
   * ordinary sandboxes, but a vault plan cannot inject anywhere.
   *
   * Names only — this list never carries a credential value.
   */
  vaultCredentialHosts?: string[];
}

/**
 * One credential declaration for a vault run. Only the environment variable
 * name and the exact injection hosts are configurable; the value travels
 * through an in-memory start channel and is never part of policy or options
 * that get serialized.
 */
export interface VaultCredentialSpec {
  readonly name: string;
  readonly injectHosts: readonly string[];
}

/**
 * Vault-only start material.
 *
 * `credentials` and `allowedDomains` are metadata that may be written to the
 * policy file. `credentialEnv` is the already-decoded, in-memory value map:
 * `startSandbox` turns it into one bounded frame written to the SRT parent's
 * inherited pipe FD. It must never be serialized, logged, written to disk, or
 * placed in argv or a spawn environment.
 */
export interface VaultStartOptions {
  readonly credentials: readonly VaultCredentialSpec[];
  /** Compiled exact `host:443` / `host:8443` entries; never wildcards. */
  readonly allowedDomains: readonly string[];
  /** @internal Owner-provided values; in-memory only. */
  readonly credentialEnv?: Readonly<Record<string, string>>;
}

/** How one sandbox's Peri backend is supervised. */
export type SandboxProviderKind = 'macos-process-group' | 'systemd-user-unit' | 'linux-process-group';

export interface SandboxRuntimeInfo {
  readonly provider: SandboxProviderKind;
  /** Transient systemd unit on Linux; null for process-group providers. */
  readonly unit: string | null;
  /** Launcher/backend pid when known. */
  readonly pid: number | null;
}

export interface SandboxStatus {
  readonly id: string;
  readonly runId: string;
  readonly state: SandboxState;
  /**
   * Historical endpoint URL. It is connectable only while `endpointActive` is
   * true; after `close()` this value is kept for diagnostics, not for reuse.
   */
  readonly mcpUrl: string;
  /**
   * Whether `mcpUrl` currently accepts requests (state is `ready`).
   *
   * Optional only so structural implementers of `SandboxStatus` keep
   * compiling; `ManagedSandboxInstance` always provides it.
   */
  readonly endpointActive?: boolean;
  readonly workspacePath: string;
  readonly sandboxRoot: string;
  readonly runtime: SandboxRuntimeInfo;
  readonly lastError: { code: SandboxErrorCode; message: string } | null;
}

export interface SandboxInstance {
  readonly id: string;
  readonly runId: string;
  readonly state: SandboxState;
  readonly mcpUrl: string;
  /** Sensitive: only for building the MCP Authorization header. */
  readonly token: string;
  readonly tokenFile: string | null;
  readonly workspacePath: string;
  readonly sandboxRoot: string;
  readonly runtime: SandboxRuntimeInfo;
  /** Swarm idle policy can opt into run-local MCP task observations. */
  watchTaskActivity?(onSettled: () => void): () => boolean;
  status(): SandboxStatus;
  close(options?: { deleteData?: boolean }): Promise<void>;
}

export interface StartSandboxOptions {
  /** Complete id: `sbx_[a-f0-9]{32}`. */
  sandboxId?: string;
  /** Alternative to `sandboxId`; derived deterministically. */
  sessionKey?: string;
  /**
   * Explicit workspace root. Must be an existing private (0700) real directory
   * outside `sandboxesRoot`; the default is `<sandboxRoot>/workspace`.
   */
  workspacePath?: string;
  sandboxesRoot?: string;
  settingsPath?: string;
  profileName?: string;
  profile?: SandboxProfile;
  /** In-memory token override; mutually exclusive with `tokenFile`. */
  token?: string;
  /** Optional persisted token inside `<sandboxRoot>`; must stay inside it. */
  tokenFile?: string;
  host?: '127.0.0.1' | '::1';
  /** Default 0 (ephemeral). An occupied explicit port is a conflict. */
  port?: number;
  periPath?: string;
  periSha256?: string;
  /**
   * Append `dirname(periPath)` to the effective profile's `runtimeReadPaths`.
   *
   * Off by default: the shared policy does not widen the public scope. Callers
   * that execute `<dir>/peri` under `sandbox-exec` (the Swarm manager) opt in.
   */
  allowPeriBinaryDirectory?: boolean;
  bashCalls?: number;
  startupTimeoutMs?: number;
  stopTimeoutMs?: number;
  minFreeBytes?: number;
  signal?: AbortSignal;
  /**
   * Vault-only material for a dedicated run. Ordinary sandboxes leave this
   * undefined; a vault run supplies names/hosts in the policy and values only
   * through the in-memory `credentialEnv` map.
   */
  vault?: VaultStartOptions;
}

export interface SandboxSettings {
  sandboxesRoot: string;
  periPath: string;
  periSha256: string;
  defaultProfile?: string;
  /** Linux transient unit prefix; defaults to "peri-sbx-". */
  unitPrefix?: string;
  profiles: Record<string, SandboxProfile>;
  startupTimeoutMs?: number;
  stopTimeoutMs?: number;
}

/** Options for one forwarded MCP request. */
export interface McpBackendRequestOptions {
  signal: AbortSignal;
  /** Outer JSON-RPC id, used only to resolve host cancellation. */
  requestId?: string | number;
  onProgress?: (progress: { progress: number; total?: number; message?: string }) => void;
}

/** One host-side subscription over the inner `subscriptions/listen` stream. */
export interface McpBackendSubscriptionOptions {
  signal: AbortSignal;
  /** Host JSON-RPC id; the only id exposed back to the host. */
  requestId: string | number;
  sink: (notification: { method: string; params?: Record<string, unknown> }) => void;
}

export interface McpBackendSubscription {
  honoredFilter: unknown;
  close(): Promise<void>;
  closed: Promise<'local' | 'graceful' | 'remote'>;
}

/**
 * Minimal backend surface consumed by the HTTP MCP handler and the instance.
 *
 * The bridge is protocol-transparent: capabilities, identity, requests and
 * notifications are read from / forwarded to the inner MCP client without
 * filtering or rewriting.
 */
export interface McpBackendPort {
  readonly runId: string;
  watchTaskActivity?(onSettled: () => void): () => boolean;
  serverCapabilities(): import('@modelcontextprotocol/client').ServerCapabilities | undefined;
  serverInfo(): import('@modelcontextprotocol/client').Implementation | undefined;
  instructions(): string | undefined;
  request(
    method: string,
    params: Record<string, unknown>,
    options: McpBackendRequestOptions,
  ): Promise<Record<string, unknown>>;
  notify(notification: { method: string; params?: Record<string, unknown> }): Promise<void>;
  subscribe(filter: Record<string, unknown>, options: McpBackendSubscriptionOptions): Promise<McpBackendSubscription>;
  cancel(requestId: string | number): void;
  close(): Promise<void>;
}
