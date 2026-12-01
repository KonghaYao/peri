import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const cli = fileURLToPath(new URL('../src/cli.js', import.meta.url));

function runCli(args: string[]): ReturnType<typeof spawnSync> & { stdout: string; stderr: string } {
  return spawnSync(process.execPath, [cli, ...args], { encoding: 'utf8' }) as ReturnType<typeof spawnSync> & {
    stdout: string;
    stderr: string;
  };
}

test('CLI --help prints usage on stdout and exits 0 without a stack', () => {
  for (const flag of ['--help', '-h', 'help']) {
    const result = runCli([flag]);
    assert.equal(result.status, 0, `${flag} should exit 0`);
    assert.match(result.stdout, /Usage:/);
    assert.match(result.stdout, /peri-sandbox doctor/);
    assert.doesNotMatch(result.stdout, /\n\s+at /);
    assert.doesNotMatch(result.stderr, /\n\s+at /);
  }
});

test('an unknown command is a clear error, not a stack trace', () => {
  const result = runCli(['definitely-not-a-command']);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /unknown command: definitely-not-a-command/);
  assert.match(result.stderr, /Usage:/);
  assert.doesNotMatch(result.stderr, /\n\s+at /);
});

test('doctor reports supported:false for a Peri without workspace confinement', () => {
  const root = mkdtempSync(join(tmpdir(), 'peri-cli-doctor-'));
  try {
    const sandboxesRoot = join(root, 'sandboxes');
    mkdirSync(sandboxesRoot, { mode: 0o700 });
    const periPath = join(root, 'peri');
    writeFileSync(
      periPath,
      '#!/bin/sh\necho "Usage: peri mcp-start [OPTIONS]"\necho "      --workspace <WORKSPACE>  This is not an OS sandbox"\nexit 0\n',
      { mode: 0o755 },
    );
    const settingsPath = join(root, 'settings.json');
    writeFileSync(
      settingsPath,
      JSON.stringify({
        sandboxesRoot,
        periPath,
        periSha256: createHash('sha256').update(readFileSync(periPath)).digest('hex'),
        defaultProfile: 'default',
        profiles: {
          default: {
            allowedDomains: [],
            runtimeReadPaths: ['/usr'],
            memoryMax: '1G',
            tasksMax: 32,
            cpuQuota: '100%',
          },
        },
      }),
    );

    const result = runCli(['doctor', '--settings', settingsPath]);
    assert.equal(result.status, 1);
    assert.doesNotMatch(result.stderr, /\n\s+at /);
    const report = JSON.parse(result.stdout) as {
      supported: boolean;
      platform: string;
      settings: string;
      periPath: string;
      residualUnits: unknown[];
      staleLocks: unknown[];
      checks: { periWorkspaceConfinement: { supported: boolean; reason?: string; probe: string } };
    };
    assert.equal(report.supported, false);
    assert.equal(report.platform, process.platform);
    assert.equal(report.settings, settingsPath);
    assert.equal(report.periPath, periPath);
    assert(Array.isArray(report.residualUnits));
    assert(Array.isArray(report.staleLocks));
    assert.equal(report.checks.periWorkspaceConfinement.supported, false);
    assert.match(report.checks.periWorkspaceConfinement.reason ?? '', /--confine-to-workspace/);
    assert.match(report.checks.periWorkspaceConfinement.probe, /mcp-start --help$/);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
