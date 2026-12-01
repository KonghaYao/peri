import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { SandboxError } from '../src/instance/types.js';
import { assertPeriWorkspaceConfinement, probePeriCapabilities } from '../src/runtime/peri-capabilities.js';

function withPeri(script: string, operation: (periPath: string) => void): void {
  const root = mkdtempSync(join(tmpdir(), 'peri-capabilities-'));
  try {
    const periPath = join(root, 'peri');
    writeFileSync(periPath, script, { mode: 0o755 });
    operation(periPath);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

test('probe accepts a Peri whose mcp-start help lists workspace confinement', () => {
  withPeri(
    '#!/bin/sh\necho "Usage: peri mcp-start [OPTIONS]"\necho "      --confine-to-workspace  Confine file tools"\nexit 0\n',
    (periPath) => {
      const capabilities = probePeriCapabilities(periPath);
      assert.equal(capabilities.workspaceConfinement.supported, true);
      assert.equal(capabilities.workspaceConfinement.reason, undefined);
      assert.equal(capabilities.workspaceConfinement.probe, `${periPath} mcp-start --help`);
      assert.doesNotThrow(() => assertPeriWorkspaceConfinement(periPath));
    },
  );
});

test("probe accepts the option even when clap help exits 1 through Peri's error handler", () => {
  withPeri(
    '#!/bin/sh\necho "Usage: peri mcp-start [OPTIONS]"\necho "Options:"\necho "      --confine-to-workspace  Confine file tools"\nexit 1\n',
    (periPath) => {
      const capabilities = probePeriCapabilities(periPath);
      assert.equal(capabilities.workspaceConfinement.supported, true);
      assert.doesNotThrow(() => assertPeriWorkspaceConfinement(periPath));
    },
  );
});

test('probe rejects a Peri whose help only mentions the flag inside another description', () => {
  withPeri(
    '#!/bin/sh\necho "Usage: peri mcp-start [OPTIONS]"\necho "      --workspace <WORKSPACE>  opt-in via --confine-to-workspace; not an OS sandbox"\nexit 1\n',
    (periPath) => {
      const { workspaceConfinement } = probePeriCapabilities(periPath);
      assert.equal(workspaceConfinement.supported, false);
      assert.match(workspaceConfinement.reason ?? '', /did not list --confine-to-workspace as an option/);
    },
  );
});

test('probe rejects a Peri whose help omits workspace confinement', () => {
  withPeri(
    '#!/bin/sh\necho "Usage: peri mcp-start [OPTIONS]"\necho "      --workspace <WORKSPACE>  This is not an OS sandbox"\nexit 0\n',
    (periPath) => {
      const { workspaceConfinement } = probePeriCapabilities(periPath);
      assert.equal(workspaceConfinement.supported, false);
      assert.match(workspaceConfinement.reason ?? '', /--confine-to-workspace/);
      assert.match(workspaceConfinement.reason ?? '', /mcp-start --help/);
      assert.throws(
        () => assertPeriWorkspaceConfinement(periPath),
        (error: unknown) =>
          error instanceof SandboxError &&
          error.code === 'unsupported_environment' &&
          /--confine-to-workspace/.test(error.message),
      );
    },
  );
});

test('probe reports a clap-style rejection as an actionable environment error', () => {
  withPeri(
    '#!/bin/sh\necho "error: unexpected argument \'--confine-to-workspace\' found" >&2\nexit 2\n',
    (periPath) => {
      const { workspaceConfinement } = probePeriCapabilities(periPath);
      assert.equal(workspaceConfinement.supported, false);
      assert.match(workspaceConfinement.reason ?? '', /exited with status 2/);
      assert.match(workspaceConfinement.reason ?? '', /unexpected argument/);
      assert.match(workspaceConfinement.reason ?? '', /--confine-to-workspace/);
    },
  );
});

test('probe reports an unavailable Peri executable without throwing', () => {
  const root = mkdtempSync(join(tmpdir(), 'peri-capabilities-'));
  try {
    const missing = join(root, 'missing-peri');
    const { workspaceConfinement } = probePeriCapabilities(missing);
    assert.equal(workspaceConfinement.supported, false);
    assert.match(workspaceConfinement.reason ?? '', /Could not run Peri capability probe/);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
