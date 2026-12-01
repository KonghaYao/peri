#!/usr/bin/env node
import { join, resolve } from 'node:path';
import { resolveSandboxId } from './instance/options.js';
import { defaultSettingsPath, initSettings, loadSettings } from './instance/settings.js';
import { findStaleLocks } from './instance/workspace.js';
import { startSandbox } from './instance/start.js';
import { SandboxError } from './instance/types.js';
import { probePeriCapabilities } from './runtime/peri-capabilities.js';
import { providerFor } from './runtime/provider.js';

const USAGE = [
  'Usage:',
  '  peri-sandbox init   [--settings /absolute/settings.json]',
  '  peri-sandbox doctor [--settings /absolute/settings.json]',
  '  peri-sandbox run    [--settings /absolute/settings.json] [--sandbox-id sbx_...] [--session-key key] [--port n] [--profile name]',
  '  peri-sandbox --help',
].join('\n');

function printUsage(stream: NodeJS.WriteStream): void {
  stream.write(`${USAGE}\n`);
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function entryError(error: unknown): string {
  return error instanceof SandboxError ? `[${error.code}] ${error.message}` : messageOf(error);
}

async function doctorCommand(settingsPath: string | undefined): Promise<void> {
  const settings = loadSettings(settingsPath);
  const provider = providerFor(process.platform, {
    unitPrefix: settings.unitPrefix,
    stopTimeoutMs: settings.stopTimeoutMs,
  });
  const checks: Record<string, unknown> = {};
  let environmentError: string | undefined;
  try {
    await provider.doctor({
      sandboxesRoot: settings.sandboxesRoot,
      periPath: settings.periPath,
      periSha256: settings.periSha256,
      unitPrefix: settings.unitPrefix ?? 'peri-sbx-',
      profiles: settings.profiles,
      startupTimeoutMs: settings.startupTimeoutMs ?? 45_000,
    });
    checks.environment = { ok: true };
  } catch (error) {
    environmentError = entryError(error);
    checks.environment = { ok: false, error: environmentError };
  }

  // Same probe the start path uses; `supported` must not be true for a Peri
  // build that cannot launch with `--confine-to-workspace`.
  const capabilities = probePeriCapabilities(settings.periPath);
  checks.periWorkspaceConfinement = capabilities.workspaceConfinement;

  let residualUnits: string[] = [];
  try {
    residualUnits = provider.findResidualUnits ? await provider.findResidualUnits() : [];
  } catch (error) {
    checks.residualUnits = { ok: false, error: entryError(error) };
  }

  const supported = environmentError === undefined && capabilities.workspaceConfinement.supported;
  console.log(
    JSON.stringify(
      {
        supported,
        platform: process.platform,
        settings: settingsPath ?? defaultSettingsPath(),
        periPath: settings.periPath,
        residualUnits,
        staleLocks: findStaleLocks(settings.sandboxesRoot),
        ...(environmentError === undefined ? {} : { error: environmentError }),
        checks,
      },
      null,
      2,
    ),
  );
  if (!supported) process.exitCode = 1;
}

async function main(): Promise<void> {
  const [command, ...args] = process.argv.slice(2);
  const option = (key: string): string | undefined => {
    const index = args.indexOf(key);
    return index < 0 ? undefined : args[index + 1];
  };
  const settingsOption = option('--settings');

  if (command === '--help' || command === '-h' || command === 'help') {
    printUsage(process.stdout);
    return;
  }
  if (command === undefined) {
    printUsage(process.stderr);
    process.exitCode = 1;
    return;
  }
  if (args.includes('--help') || args.includes('-h')) {
    printUsage(process.stdout);
    return;
  }

  if (command === 'init') {
    console.log(await initSettings(settingsOption));
    return;
  }

  const settingsPath = settingsOption === undefined ? undefined : resolve(settingsOption);
  if (command === 'doctor') {
    await doctorCommand(settingsPath);
    return;
  }

  if (command === 'run') {
    const settings = loadSettings(settingsPath);
    const sandboxId = resolveSandboxId({ sandboxId: option('--sandbox-id'), sessionKey: option('--session-key') });
    const portOption = option('--port');
    const port = portOption === undefined ? undefined : Number(portOption);
    const instance = await startSandbox({
      settingsPath,
      sandboxId,
      tokenFile: join(settings.sandboxesRoot, sandboxId, 'token'),
      ...(port === undefined ? {} : { port }),
      ...(option('--profile') === undefined ? {} : { profileName: option('--profile') }),
    });
    console.log(
      JSON.stringify(
        {
          id: instance.id,
          mcpUrl: instance.mcpUrl,
          workspacePath: instance.workspacePath,
          tokenFile: instance.tokenFile ?? join(settings.sandboxesRoot, sandboxId, 'token'),
        },
        null,
        2,
      ),
    );
    await new Promise<void>((resolveSignal) => {
      const shutdown = () => resolveSignal();
      process.once('SIGTERM', shutdown);
      process.once('SIGINT', shutdown);
    });
    await instance.close();
    return;
  }

  console.error(`peri-sandbox: unknown command: ${command}`);
  printUsage(process.stderr);
  process.exitCode = 1;
}

void main().catch((error) => {
  // Keep CLI failures readable: no stack traces for expected environment or
  // usage errors.
  console.error(`peri-sandbox: ${entryError(error)}`);
  process.exitCode = 1;
});
