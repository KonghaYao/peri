import assert from 'node:assert/strict';
import { dirname, join } from 'node:path';
import test from 'node:test';
import {
  LinuxProcessGroupProvider,
  linuxProcessGroupArgs,
  linuxProcessGroupSpawnOptions,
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
