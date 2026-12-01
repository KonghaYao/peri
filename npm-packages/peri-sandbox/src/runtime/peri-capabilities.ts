import { spawnSync } from 'node:child_process';
import { SandboxError } from '../instance/types.js';

/** The one Peri capability every sandbox provider requires from `mcp-start`. */
export const WORKSPACE_CONFINEMENT_FLAG = '--confine-to-workspace';

const PROBE_TIMEOUT_MS = 10_000;
const MAX_OUTPUT = 8192;

export interface WorkspaceConfinementCapability {
  readonly supported: boolean;
  /** Command that produced this result; safe to show in diagnostics. */
  readonly probe: string;
  /** Actionable reason when `supported` is false. */
  readonly reason?: string;
}

export interface PeriCapabilities {
  readonly workspaceConfinement: WorkspaceConfinementCapability;
}

function firstLine(output: string): string {
  for (const line of output.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (trimmed.length > 0) return trimmed;
  }
  return '';
}

function unsupported(probe: string, reason: string): PeriCapabilities {
  return { workspaceConfinement: { supported: false, probe, reason } };
}

/**
 * Ask the configured Peri binary whether `mcp-start` advertises workspace
 * confinement.
 *
 * Every provider launches `mcp-start ... --confine-to-workspace`; a Peri build
 * that does not implement the flag exits with a clap error after the sandbox
 * directory and lock already exist. Probing `mcp-start --help` first keeps that
 * failure cheap and leaves no residue. The probe is not a security boundary:
 * the binary's SHA-256 must be verified before this runs.
 */
export function probePeriCapabilities(periPath: string): PeriCapabilities {
  const probe = `${periPath} mcp-start --help`;
  const result = spawnSync(periPath, ['mcp-start', '--help'], {
    encoding: 'utf8',
    timeout: PROBE_TIMEOUT_MS,
    maxBuffer: 1024 * 1024,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  const requirement =
    `peri-sandbox requires a Peri build whose \`mcp-start --help\` lists ${WORKSPACE_CONFINEMENT_FLAG}; ` +
    'released Peri 5.5.0 does not satisfy this requirement. Install or upgrade Peri and verify with the probe command above.';
  if (result.error) {
    const code = (result.error as NodeJS.ErrnoException).code;
    if (code === 'ETIMEDOUT')
      return unsupported(
        probe,
        `Peri capability probe timed out after ${PROBE_TIMEOUT_MS} ms: ${probe}. ${requirement}`,
      );
    return unsupported(
      probe,
      `Could not run Peri capability probe (${probe}): ${result.error.message}. ${requirement}`,
    );
  }
  const output = `${result.stdout ?? ''}\n${result.stderr ?? ''}`.slice(0, MAX_OUTPUT);
  // Peri renders clap help and then exits 1 because its top-level error handler
  // treats every clap::Error, including DisplayHelp, as a failure. The option
  // list is the capability signal; do not require exit status 0. Match only an
  // option line so a `--workspace` description that merely mentions the flag
  // cannot produce a false positive.
  if (/^[ \t]{2,}--confine-to-workspace(?:[ \t]|$)/m.test(output))
    return { workspaceConfinement: { supported: true, probe } };
  const detail = firstLine(output);
  const statusNote = result.status === 0 ? '' : ` (probe exited with status ${String(result.status)})`;
  const helpLike = result.status === 0 || /\bUsage:|\bOptions:/.test(output);
  const observed = helpLike
    ? `\`${probe}\` did not list ${WORKSPACE_CONFINEMENT_FLAG} as an option${statusNote}${
        detail.length === 0 ? '' : `: ${detail}`
      }`
    : `\`${probe}\` exited with status ${String(result.status)}${detail.length === 0 ? '' : `: ${detail}`}`;
  return unsupported(probe, `Peri does not support workspace confinement: ${observed}. ${requirement}`);
}

/** Throw `unsupported_environment` before any sandbox state is created. */
export function assertPeriWorkspaceConfinement(periPath: string): void {
  const { workspaceConfinement } = probePeriCapabilities(periPath);
  if (!workspaceConfinement.supported)
    throw new SandboxError(
      'unsupported_environment',
      workspaceConfinement.reason ?? 'Peri workspace confinement unavailable.',
    );
}
