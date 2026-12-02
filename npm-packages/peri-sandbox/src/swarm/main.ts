import { resolveVaultDeploymentProfile } from '../instance/settings.js';
import { startOrdinarySandboxWithVaultSettings, startSandboxWith } from '../instance/start.js';
import { providerFor } from '../runtime/provider.js';
import { providerBootProof } from '../vault/boot-proof.js';
import { removeStoppedVaultCaRuns, requireVaultCaRoot } from '../vault/ca-directory.js';
import { VaultRuntime } from '../vault/runtime.js';
import { srtVaultStatus } from '../vault/srt-patch.js';
import { SwarmError } from './errors.js';
import { MAX_FILE_REQUEST_BYTES } from './files.js';
import {
  idleSweepIntervalMs,
  prepareSwarmRoot,
  resolveSwarmIdleMs,
  resolveSwarmSandboxesRoot,
  SwarmManager,
} from './manager.js';
import { createSwarmRequestHandler } from './server.js';
import { lockVaultBoot } from './vault-boot-lock.js';
import {
  DEFAULT_VAULT_SOCKET_PATH,
  resolveVaultSocketPath,
  startVaultServer,
  type VaultServer,
  vaultSocketParentExists,
} from './vault-server.js';

const DEFAULT_BIND = '127.0.0.1:8081';
const LOOPBACK_HOSTS = new Set(['127.0.0.1', '::1', 'localhost']);
const ALLOW_NON_LOOPBACK_ENV = 'PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK';

export interface SwarmBindAddress {
  readonly hostname: string;
  readonly port: number;
}

export interface SwarmBindPolicy {
  /** `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK` opt-in; defaults to false. */
  allowNonLoopback?: boolean;
  /** Outer Bearer token; required for a non-loopback bind. */
  token?: string;
}

/**
 * `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK`: `1/true/yes/on` or `0/false/no/off`.
 * Any other value fails the start instead of guessing.
 */
export function parseAllowNonLoopback(value: string | undefined): boolean {
  if (value === undefined) return false;
  switch (value.trim().toLowerCase()) {
    case '1':
    case 'true':
    case 'yes':
    case 'on':
      return true;
    case '0':
    case 'false':
    case 'no':
    case 'off':
      return false;
    default:
      throw new SwarmError(
        'invalid_config',
        `${ALLOW_NON_LOOPBACK_ENV} must be one of 1/true/yes/on or 0/false/no/off: ${value}`,
      );
  }
}

/**
 * Parse `PERI_SWARM_BUN_BIND`. Loopback stays the default; a non-loopback
 * host needs the explicit opt-in **and** the outer Bearer token, because the
 * token is the only authentication in front of the service.
 */
export function parseSwarmBind(value: string, policy: SwarmBindPolicy = {}): SwarmBindAddress {
  const trimmed = value.trim();
  let hostname: string;
  let portText: string;
  if (trimmed.startsWith('[')) {
    const end = trimmed.indexOf(']');
    if (end === -1 || trimmed[end + 1] !== ':')
      throw new SwarmError('invalid_config', `PERI_SWARM_BUN_BIND must be host:port: ${value}`);
    hostname = trimmed.slice(1, end);
    portText = trimmed.slice(end + 2);
  } else {
    const separator = trimmed.lastIndexOf(':');
    if (separator <= 0) throw new SwarmError('invalid_config', `PERI_SWARM_BUN_BIND must be host:port: ${value}`);
    hostname = trimmed.slice(0, separator);
    portText = trimmed.slice(separator + 1);
  }
  if (!LOOPBACK_HOSTS.has(hostname)) {
    if (policy.allowNonLoopback !== true)
      throw new SwarmError(
        'invalid_config',
        `PERI_SWARM_BUN_BIND host must be loopback; set ${ALLOW_NON_LOOPBACK_ENV}=1 only behind a trusted ` +
          `ingress and with PERI_SWARM_BUN_TOKEN set: ${hostname}`,
      );
    if (policy.token === undefined || policy.token.length === 0)
      throw new SwarmError(
        'invalid_config',
        `non-loopback PERI_SWARM_BUN_BIND requires a non-empty PERI_SWARM_BUN_TOKEN: ${hostname}`,
      );
  }
  if (!/^\d{1,5}$/.test(portText))
    throw new SwarmError('invalid_config', `PERI_SWARM_BUN_BIND port must be an integer: ${value}`);
  const port = Number(portText);
  if (port < 1 || port > 65_535)
    throw new SwarmError('invalid_config', `PERI_SWARM_BUN_BIND port must be between 1 and 65535: ${value}`);
  return { hostname, port };
}

function tokenFromEnv(value: string | undefined): string | undefined {
  if (value === undefined) return undefined;
  if (value.length === 0 || /\s/.test(value))
    throw new SwarmError('invalid_config', 'PERI_SWARM_BUN_TOKEN must be non-empty and contain no whitespace.');
  return value;
}

export interface SwarmVaultHandle {
  readonly runtime: VaultRuntime | null;
  readonly server: VaultServer | null;
  readonly socketPath: string | null;
  close(): Promise<void>;
}

/**
 * Start the private vault listener when the deployment configured it.
 *
 * An explicit `PERI_SWARM_BUN_VAULT_SOCKET` is authoritative: every failure is
 * fatal. Without it the default path is used only when its private directory
 * already exists (the Compose overlay pre-creates it), so an ordinary
 * non-vault deployment keeps working. The listener never starts without the
 * bridge Bearer.
 */
export async function startSwarmVault(options: {
  readonly root: string;
  readonly idleMs?: number;
  readonly token?: string;
  readonly env?: NodeJS.ProcessEnv;
}): Promise<SwarmVaultHandle> {
  const env = options.env ?? process.env;
  const configured = env.PERI_SWARM_BUN_VAULT_SOCKET;
  const explicit = configured !== undefined && configured.trim().length > 0;
  const socketPath = resolveVaultSocketPath(explicit ? configured : undefined);
  const enabled = explicit || (options.token !== undefined && vaultSocketParentExists(socketPath));
  if (!enabled) {
    console.log(JSON.stringify({ event: 'vault_listener_disabled', socketPath: DEFAULT_VAULT_SOCKET_PATH }));
    return { runtime: null, server: null, socketPath: null, close: async () => {} };
  }
  if (options.token === undefined)
    throw new SwarmError('invalid_config', 'the vault listener requires PERI_SWARM_BUN_TOKEN.');
  const profile = resolveVaultDeploymentProfile();
  const provider = providerFor(process.platform, { selection: env.PERI_SANDBOX_PROVIDER });
  const root = prepareSwarmRoot(options.root);
  const unlock = await lockVaultBoot(root);
  let runtime: VaultRuntime;
  let server: VaultServer;
  try {
    // 从读预留、检查旧 scope 到监听建立始终持锁；旧 owner 不可能迟到启动。
    const scopes = provider.vaultScopes?.(root);
    let caAvailable = false;
    if (provider.supportsCredentialEnv && scopes !== undefined) {
      try {
        requireVaultCaRoot();
        caAvailable = true;
      } catch {
        // 仍可响应握手，但不能签发 Vault 启动许可。
      }
    }
    const confirmBoot = providerBootProof(scopes);
    runtime = new VaultRuntime({
      root,
      idleMs: options.idleMs,
      deployment: {
        allowedDomains: profile.allowedDomains,
        credentialHosts: profile.vaultCredentialHosts ?? [],
      },
      srt: srtVaultStatus(),
      provider: {
        kind: provider.kind,
        supported: caAvailable,
        bootProof: (bootRoot, reservations) => {
          if (!confirmBoot(bootRoot, reservations)) return false;
          try {
            removeStoppedVaultCaRuns(requireVaultCaRoot(), bootRoot);
            return true;
          } catch {
            return false;
          }
        },
        scopes,
      },
      startSandbox: (options) => startSandboxWith(options, { provider }),
    });
    server = await startVaultServer({ runtime, token: options.token, socketPath });
  } catch (error) {
    unlock();
    throw error;
  }
  console.log(
    JSON.stringify({
      event: 'vault_listener_listening',
      socketPath: server.socketPath,
      provider: runtime.providerKind,
      providerSupported: runtime.providerSupported,
      bootConfirmed: runtime.bootConfirmed,
      srtAvailable: runtime.srtStatus.available,
      srtFingerprint: runtime.srtStatus.fingerprint,
      bootId: runtime.bootId,
    }),
  );
  return {
    runtime,
    server,
    socketPath: server.socketPath,
    close: async () => {
      server.stop();
      await runtime.closeAll();
      unlock();
    },
  };
}

/**
 * Start the local swarm sandbox HTTP service.
 *
 * The sandbox lifecycle, settings and `PERI_PATH` handling stay in
 * `startSandbox()`; this entrypoint only adds the HTTP surface and bindings.
 */
export async function main(): Promise<void> {
  const allowNonLoopback = parseAllowNonLoopback(process.env.PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK);
  const token = tokenFromEnv(process.env.PERI_SWARM_BUN_TOKEN);
  const bind = parseSwarmBind(process.env.PERI_SWARM_BUN_BIND ?? DEFAULT_BIND, {
    allowNonLoopback,
    ...(token === undefined ? {} : { token }),
  });
  const root = resolveSwarmSandboxesRoot(process.env.PERI_SWARM_SANDBOXES_ROOT);
  const idleMs = resolveSwarmIdleMs(process.env.PERI_SWARM_IDLE_MS);
  const vault = await startSwarmVault({ root, idleMs, ...(token === undefined ? {} : { token }) });

  let manager: SwarmManager;
  let server: ReturnType<typeof Bun.serve>;
  try {
    manager = new SwarmManager({
      root,
      idleMs,
      ...(vault.runtime === null ? {} : { startSandbox: startOrdinarySandboxWithVaultSettings }),
    });
    const handler = createSwarmRequestHandler({ manager, ...(token === undefined ? {} : { token }) });
    server = Bun.serve({
      hostname: bind.hostname,
      port: bind.port,
      // Long MCP calls and `subscriptions/listen` streams must survive idle windows.
      idleTimeout: 255,
      // One hard ceiling for the whole bridge. File writes are already bounded
      // by the decoded-size limit and the write admission; a larger body can
      // only be an oversized or abusive request, and refusing it here keeps it
      // out of memory before the router runs.
      maxRequestBodySize: MAX_FILE_REQUEST_BYTES,
      fetch: (request) => handler(request),
    });
  } catch (error) {
    await vault.close().catch(() => undefined);
    throw error;
  }

  // Coalesce timer ticks while a provider is stopping. Zero disables the sweep.
  const sweepIntervalMs = idleSweepIntervalMs(idleMs) || (vault.runtime === null ? 0 : 30_000);
  let activeSweep: Promise<void> | undefined;
  const sweepTimer =
    sweepIntervalMs === 0
      ? null
      : setInterval(() => {
          if (activeSweep) return;
          const swarmSweep = manager
            .sweepIdle()
            .then((result) => {
              if (result.reclaimed.length > 0 || result.inFlight.length > 0)
                console.log(
                  JSON.stringify({
                    event: 'swarm_idle_sweep',
                    idleMs,
                    reclaimed: result.reclaimed,
                    inFlight: result.inFlight,
                  }),
                );
            })
            .catch((error: unknown) => {
              console.error('swarm idle sweep failed', error);
            });
          const vaultSweep = vault.runtime?.sweepIdle().catch(() => {
            console.error(JSON.stringify({ event: 'vault_idle_stop_unconfirmed' }));
          });
          activeSweep = Promise.all([swarmSweep, vaultSweep]).then(() => {
            activeSweep = undefined;
          });
        }, sweepIntervalMs);
  sweepTimer?.unref();

  console.log(
    JSON.stringify({
      event: 'swarm_server_listening',
      url: `http://${bind.hostname}:${server.port}`,
      sandboxesRoot: manager.root,
      auth: token !== undefined,
      vaultSocket: vault.socketPath,
      idleMs,
      idleSweepIntervalMs: sweepIntervalMs,
      pid: process.pid,
    }),
  );

  let shuttingDown = false;
  const shutdown = async (signal: string): Promise<void> => {
    if (shuttingDown) return;
    shuttingDown = true;
    manager.stopAcceptingSeeds();
    console.log(JSON.stringify({ event: 'swarm_server_stopping', signal }));
    if (sweepTimer !== null) clearInterval(sweepTimer);
    let exitCode = 0;
    try {
      await vault.close();
    } catch {
      exitCode = 1;
      console.error(JSON.stringify({ event: 'vault_shutdown_stop_unconfirmed' }));
    }
    await activeSweep;
    server.stop(true);
    try {
      await manager.closeAll();
    } catch (error) {
      console.error('swarm shutdown did not close every sandbox', error);
    }
    process.exit(exitCode);
  };
  process.once('SIGINT', () => void shutdown('SIGINT'));
  process.once('SIGTERM', () => void shutdown('SIGTERM'));
}

if (import.meta.main) {
  main().catch((error: unknown) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  });
}
