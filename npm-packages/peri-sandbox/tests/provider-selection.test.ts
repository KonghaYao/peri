import assert from 'node:assert/strict';
import test from 'node:test';
import { SandboxError } from '../src/instance/types.js';
import { LinuxProcessGroupProvider } from '../src/runtime/linux-process-group-provider.js';
import { MacProvider } from '../src/runtime/mac-provider.js';
import { providerFor } from '../src/runtime/provider.js';
import { SystemdProvider } from '../src/runtime/systemd-provider.js';

test('auto keeps the platform default provider', () => {
  assert.equal(providerFor('darwin', { selection: 'auto' }).kind, 'macos-process-group');
  assert.equal(providerFor('linux', { selection: 'auto' }).kind, 'systemd-user-unit');
  assert(providerFor('darwin', { selection: 'auto' }) instanceof MacProvider);
  assert(providerFor('linux', { selection: 'auto' }) instanceof SystemdProvider);
});

test('explicit selections override the Linux platform default', () => {
  assert(providerFor('linux', { selection: 'systemd' }) instanceof SystemdProvider);
  assert(providerFor('linux', { selection: 'process-group' }) instanceof LinuxProcessGroupProvider);
  assert.equal(providerFor('linux', { selection: 'process-group' }).kind, 'linux-process-group');
});

test('an explicit selection fails outside its platform instead of falling back', () => {
  assert.throws(
    () => providerFor('darwin', { selection: 'systemd' }),
    (error: unknown) =>
      error instanceof SandboxError && error.code === 'unsupported_environment' && /requires linux/.test(error.message),
  );
  assert.throws(
    () => providerFor('darwin', { selection: 'process-group' }),
    (error: unknown) =>
      error instanceof SandboxError && error.code === 'unsupported_environment' && /requires linux/.test(error.message),
  );
});

test('unknown selections and unsupported platforms are diagnosable', () => {
  for (const selection of ['docker', ''])
    assert.throws(
      () => providerFor('linux', { selection }),
      (error: unknown) =>
        error instanceof SandboxError &&
        error.code === 'invalid_options' &&
        /PERI_SANDBOX_PROVIDER must be auto, systemd or process-group/.test(error.message),
    );
  assert.throws(
    () => providerFor('freebsd', { selection: 'auto' }),
    (error: unknown) =>
      error instanceof SandboxError &&
      error.code === 'unsupported_environment' &&
      /Unsupported platform: freebsd/.test(error.message),
  );
});

test('PERI_SANDBOX_PROVIDER supplies the selection when options omit it', () => {
  const previous = process.env.PERI_SANDBOX_PROVIDER;
  process.env.PERI_SANDBOX_PROVIDER = 'process-group';
  try {
    assert(providerFor('linux') instanceof LinuxProcessGroupProvider);
  } finally {
    if (previous === undefined) delete process.env.PERI_SANDBOX_PROVIDER;
    else process.env.PERI_SANDBOX_PROVIDER = previous;
  }
});
