import { SwarmError } from './errors.js';
import { idleSweepIntervalMs, resolveSwarmIdleMs, resolveSwarmSandboxesRoot, SwarmManager } from './manager.js';
import { createSwarmRequestHandler } from './server.js';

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
  const manager = new SwarmManager({ root, idleMs });
  const handler = createSwarmRequestHandler({ manager, ...(token === undefined ? {} : { token }) });

  const server = Bun.serve({
    hostname: bind.hostname,
    port: bind.port,
    // Long MCP calls and `subscriptions/listen` streams must survive idle windows.
    idleTimeout: 255,
    fetch: (request) => handler(request),
  });

  // Coalesce timer ticks while a provider is stopping. Zero disables the sweep.
  const sweepIntervalMs = idleSweepIntervalMs(idleMs);
  let activeSweep: Promise<void> | undefined;
  const sweepTimer =
    sweepIntervalMs === 0
      ? null
      : setInterval(() => {
          if (activeSweep) return;
          activeSweep = manager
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
            })
            .finally(() => {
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
      idleMs,
      idleSweepIntervalMs: sweepIntervalMs,
      pid: process.pid,
    }),
  );

  let shuttingDown = false;
  const shutdown = async (signal: string): Promise<void> => {
    if (shuttingDown) return;
    shuttingDown = true;
    console.log(JSON.stringify({ event: 'swarm_server_stopping', signal }));
    if (sweepTimer !== null) clearInterval(sweepTimer);
    await activeSweep;
    server.stop(true);
    try {
      await manager.closeAll();
    } catch (error) {
      console.error('swarm shutdown did not close every sandbox', error);
    }
    process.exit(0);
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
