import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { SandboxError } from '../src/instance/types.js';
import {
  LinuxProcessGroupProvider,
  groupLeaderOwnership,
  linuxProcessGroupArgs,
  linuxProcessGroupSpawnOptions,
  liveProcessGroupMember,
} from '../src/runtime/linux-process-group-provider.js';
import type { ProviderStartOptions } from '../src/runtime/provider.js';
import { srtRuntime } from '../src/runtime/srt.js';

const sandboxId = `sbx_${'a'.repeat(32)}`;
const options: ProviderStartOptions = {
  sandboxId,
  runId: `run_${'b'.repeat(24)}`,
  sandboxesRoot: '/tmp/peri-sandbox-test',
  sandboxRoot: `/tmp/peri-sandbox-test/${sandboxId}`,
  workspacePath: `/tmp/peri-sandbox-test/${sandboxId}/workspace`,
  homePath: `/tmp/peri-sandbox-test/${sandboxId}/home`,
  policyPath: `/tmp/peri-sandbox-test/${sandboxId}/policy.json`,
  profile: { allowedDomains: [], runtimeReadPaths: [], memoryMax: '1G', tasksMax: 16, cpuQuota: '100%' },
  periPath: '/usr/local/bin/peri',
};

test('Linux process-group provider reports its runtime kind', () => {
  assert.equal(new LinuxProcessGroupProvider().kind, 'linux-process-group');
});

test('Linux process-group launch uses SRT with the sandbox profile and workspace', () => {
  assert.deepEqual(linuxProcessGroupArgs(options), [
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
  ]);
});

test('Linux process-group spawn pins HOME/TMPDIR under the sandbox and drops host secrets', () => {
  const spec = linuxProcessGroupSpawnOptions(options);
  const env = spec.env as Record<string, string | undefined>;
  const tmp = join(options.homePath, 'tmp');
  assert.equal(spec.detached, true);
  assert.equal(spec.cwd, options.sandboxRoot);
  assert.equal(env.HOME, options.homePath);
  assert.equal(env.XDG_CONFIG_HOME, join(options.homePath, '.config'));
  assert.equal(env.GIT_TEMPLATE_DIR, join(options.homePath, '.git-template'));
  assert.equal(env.TMPDIR, tmp);
  assert.equal(env.CLAUDE_CODE_TMPDIR, join(tmp, 'claude'));
  assert.equal(env.LANG, 'C.UTF-8');
  assert.deepEqual(Object.keys(env).sort(), [
    'CLAUDE_CODE_TMPDIR',
    'GIT_TEMPLATE_DIR',
    'HOME',
    'LANG',
    'PATH',
    'TMPDIR',
    'XDG_CONFIG_HOME',
  ]);
  assert.equal(env.PERI_MODEL_API_KEY, undefined);
  assert.equal(env.PERI_STORAGE_TOKEN, undefined);
  assert.equal(env.HTTP_PROXY, undefined);
  assert.equal(env.HTTPS_PROXY, undefined);
  assert(env.PATH?.split(':').includes(dirname(process.execPath)));
});

/**
 * `/proc/<pid>/stat` fixture. After `comm`, field 1 is the state, field 3 the
 * process group and field 20 (index 19) the start time.
 */
function writeProcEntry(
  procRoot: string,
  pid: number,
  state: string,
  pgrp: number,
  started: string,
  argv?: string[],
): void {
  const directory = join(procRoot, String(pid));
  mkdirSync(directory, { recursive: true });
  writeFileSync(
    join(directory, 'stat'),
    // Trailing `0` keeps `started` away from the newline: the real file has ~30
    // more fields after the start time.
    `${pid} (probe) ${[state, '1', String(pgrp), ...Array(16).fill('0'), started, '0'].join(' ')}\n`,
  );
  if (argv !== undefined) writeFileSync(join(directory, 'cmdline'), `${argv.join('\0')}\0`);
}

function withProcFixture(run: (procRoot: string) => void): void {
  const procRoot = mkdtempSync(join(tmpdir(), 'peri-proc-'));
  try {
    run(procRoot);
  } finally {
    rmSync(procRoot, { recursive: true, force: true });
  }
}

test('Linux process-group liveness ignores zombie members', () => {
  withProcFixture((procRoot) => {
    writeProcEntry(procRoot, 10, 'S', 500, '1000');
    writeProcEntry(procRoot, 11, 'Z', 500, '1001');
    writeProcEntry(procRoot, 12, 'S', 600, '1002');
    writeFileSync(join(procRoot, 'cpuinfo'), 'not a process');
    assert.equal(liveProcessGroupMember(procRoot, 500), true);
    assert.equal(liveProcessGroupMember(procRoot, 600), true);
    assert.equal(liveProcessGroupMember(procRoot, 700), false);

    // A failed start leaves only the unreaped leader behind: the group is gone.
    rmSync(join(procRoot, '10'), { recursive: true });
    assert.equal(liveProcessGroupMember(procRoot, 500), false);

    assert.throws(
      () => liveProcessGroupMember(join(procRoot, 'missing'), 500),
      (error: unknown) => error instanceof SandboxError && error.code === 'stop_incomplete',
    );
  });
});

test('Linux process-group leader ownership rejects reused pids and accepts an exited leader', () => {
  const expected = { cli: srtRuntime().cli, policyPath: '/tmp/policy.json' };
  withProcFixture((procRoot) => {
    const owned = [expected.cli, '--settings', expected.policyPath, '--', '/usr/local/bin/peri'];
    writeProcEntry(procRoot, 20, 'S', 20, '2000', owned);
    writeProcEntry(procRoot, 21, 'S', 21, '2001', ['bun', 'other-script.js']);
    writeProcEntry(procRoot, 22, 'Z', 22, '2002');
    writeProcEntry(procRoot, 23, 'S', 23, '2003', [expected.cli, '--settings', '/tmp/other-policy.json']);
    writeProcEntry(procRoot, 24, 'S', 24, '2004');

    assert.equal(groupLeaderOwnership(20, '2000', expected, procRoot), 'owned');
    assert.equal(groupLeaderOwnership(21, '2001', expected, procRoot), 'foreign');
    assert.equal(groupLeaderOwnership(20, '9999', expected, procRoot), 'foreign');
    assert.equal(groupLeaderOwnership(20, '', expected, procRoot), 'foreign');
    assert.equal(groupLeaderOwnership(22, '2002', expected, procRoot), 'exited');
    assert.equal(groupLeaderOwnership(23, '2003', expected, procRoot), 'foreign');
    assert.equal(groupLeaderOwnership(24, '2004', expected, procRoot), 'foreign');
    assert.equal(groupLeaderOwnership(25, '2005', expected, procRoot), 'exited');
  });
});
