import { expect, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createPeriSandboxAdapter, SandboxManager, type PeriSandboxStartOptions } from "../src/entries/sandbox";

const id = "sbx_0123456789abcdef0123456789abcdef";
const sentinel = "fixture-only-marker";
const unix = process.platform === "win32" ? test.skip : test;

async function until(condition: () => boolean): Promise<void> {
  for (let i = 0; i < 300; i++) {
    if (condition()) return;
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  throw new Error("Timed out waiting for the fixture");
}

// Exercise Node's process pipes, split frames and EOF under the same contract
// as Rust. Real workspace and MCP behavior is tested separately.
async function fixture(script: string, run: (binaryPath: string, root: string) => Promise<void>) {
  const root = mkdtempSync(join(tmpdir(), "sdk sandbox "));
  const binary = join(root, "native fixture.cjs");
  writeFileSync(binary, `#!/usr/bin/env node
const fs = require("node:fs");
const root = __dirname;
const args = process.argv.slice(2);
fs.writeFileSync(root + "/" + args[0], JSON.stringify(args));
const ready = {
  sandboxId: ${JSON.stringify(id)}, workspacePath: root,
  mcpUrl: "http://127.0.0.1:40123/mcp", token: "${sentinel}"
};
if (args[0] === "delete") process.exit(0);
process.stdin.resume().once("end", () => fs.writeFileSync(root + "/closed", "yes"));
${script}
`, { mode: 0o700 });
  try {
    await run(binary, root);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

unix("explicit launch, split ready frame, redacted snapshot, EOF before native delete", async () => {
  await fixture(`
    const frame = JSON.stringify(ready);
    process.stdout.write(frame.slice(0, 9));
    setTimeout(() => console.log(frame.slice(9)), 5);
  `, async (binaryPath, root) => {
    const adapter = createPeriSandboxAdapter({ binaryPath, settingsPath: "/a b/settings", sandboxesRoot: root });
    const manager = new SandboxManager({ adapter });
    const abort = new AbortController();
    try {
      const handle = await manager.start({
        sandboxId: id, signal: abort.signal,
        adapterOptions: { profileName: "dev", workspacePath: "/host project", port: 0, minFreeBytes: 0, bashCalls: 5 },
      });
      abort.abort();
      expect((await handle.mcpServer()).config.headers.Authorization).toBe(`Bearer ${sentinel}`);
      expect(JSON.stringify(manager.snapshot())).not.toContain(sentinel);
      const common = ["--sandbox-id", id, "--settings", "/a b/settings", "--sandboxes-root", root];
      expect(JSON.parse(readFileSync(join(root, "run"), "utf8"))).toEqual([
        "run", "--stdio", ...common, "--workspace", "/host project", "--profile", "dev",
        "--port", "0", "--bash-calls", "5", "--min-free-bytes", "0",
      ]);
      await handle.close({ deleteData: true });
      expect(existsSync(join(root, "closed"))).toBe(true);
      expect(JSON.parse(readFileSync(join(root, "delete"), "utf8"))).toEqual(["delete", ...common]);
    } finally {
      await manager.closeAll();
    }
  });
});

test("invalid options, missing binary and cancellation never fall back to another runtime", async () => {
  const adapter = createPeriSandboxAdapter({ binaryPath: join(tmpdir(), "missing-peri-sandbox-test-binary") });
  await expect(adapter.start({ sandboxId: id })).rejects.toMatchObject({ code: "unsupported_environment" });
  await expect(adapter.start({ sandboxId: id, signal: AbortSignal.abort() })).rejects.toMatchObject({ code: "cancelled" });
  await expect(adapter.start({ sandboxId: id, options: { port: -1 } })).rejects.toMatchObject({ code: "invalid_options" });
  await expect(adapter.start({
    sandboxId: id, options: { unknown: "unsupported" } as PeriSandboxStartOptions,
  })).rejects.toMatchObject({ code: "invalid_options" });
  await expect(adapter.deleteData!("not-an-id")).rejects.toMatchObject({ code: "invalid_options" });
});

unix("abort during startup and manager deadline both close stdin", async () => {
  for (const abort of [true, false]) {
    await fixture("", async (binaryPath, root) => {
      const controller = new AbortController();
      const manager = new SandboxManager({ adapter: createPeriSandboxAdapter({ binaryPath }) });
      const pending = manager.start({ sandboxId: id, signal: controller.signal, startupTimeoutMs: abort ? 3000 : 200 });
      const checked = pending.catch((error) => error);
      if (abort) {
        await until(() => existsSync(join(root, "run")));
        controller.abort();
      }
      expect(await checked).toMatchObject({ code: abort ? "cancelled" : "start_failed" });
      await until(() => existsSync(join(root, "closed")));
      expect(manager.size).toBe(0);
    });
  }
});

unix("invalid, oversized and mismatched readiness never expose the frame and release the child", async () => {
  for (const script of [
    'console.log(ready.token + "{")',
    'console.log("x".repeat(70000) + ready.token)',
    'console.log(JSON.stringify({...ready, sandboxId: "different"}))',
    'console.log(JSON.stringify({...ready, mcpUrl: "https://example.invalid/mcp"}))',
  ]) {
    await fixture(script, async (binaryPath, root) => {
      const adapter = createPeriSandboxAdapter({ binaryPath });
      const error = await adapter.start({ sandboxId: id }).catch((reason) => reason);
      expect(error.code).toBe("start_failed");
      expect(String(error)).not.toContain(sentinel);
      expect(existsSync(join(root, "closed"))).toBe(true);
    });
  }
});

unix("native failure preserves the stable code without replaying stderr", async () => {
  await fixture(`
    console.error(JSON.stringify({code:"conflict", message: ready.token}));
    process.exitCode = 1;
    process.stdin.unref();
  `, async (binaryPath) => {
    const adapter = createPeriSandboxAdapter({ binaryPath });
    const error = await adapter.start({ sandboxId: id }).catch((reason) => reason);
    expect(error.code).toBe("conflict");
    expect(String(error)).not.toContain(sentinel);
  });
});

unix("unexpected child exit invalidates the live endpoint", async () => {
  await fixture(`
    console.log(JSON.stringify(ready));
    setInterval(() => { if (fs.existsSync(root + "/finish")) process.exit(1); }, 10);
  `, async (binaryPath, root) => {
    const manager = new SandboxManager({ adapter: createPeriSandboxAdapter({ binaryPath }) });
    const handle = await manager.start({ sandboxId: id });
    writeFileSync(join(root, "finish"), "");
    await until(() => handle.state === "failed");
    expect(handle.endpoint()).toBeNull();
    await expect(handle.mcpServer()).rejects.toMatchObject({ code: "not_ready" });
    await manager.closeAll();
  });
});

unix("failed native stop never deletes data", async () => {
  await fixture(`
    console.log(JSON.stringify(ready));
    process.stdin.on("end", () => { process.exitCode = 1; });
  `, async (binaryPath, root) => {
    const manager = new SandboxManager({ adapter: createPeriSandboxAdapter({ binaryPath }) });
    const handle = await manager.start({ sandboxId: id });
    await expect(handle.close({ deleteData: true })).rejects.toMatchObject({ code: "stop_incomplete" });
    expect(existsSync(join(root, "delete"))).toBe(false);
    expect(manager.size).toBe(1);
  });
});

unix("a host deadline preserves the handle until a late native shutdown can be confirmed", async () => {
  await fixture(`
    process.stdin.on("end", () => {
      const timer = setInterval(() => {
        if (fs.existsSync(root + "/finish")) {
          clearInterval(timer);
          fs.writeFileSync(root + "/confirmed", "yes");
        }
      }, 10);
      setTimeout(() => clearInterval(timer), 3000).unref();
    });
    console.log(JSON.stringify(ready));
  `, async (binaryPath, root) => {
    const manager = new SandboxManager({
      adapter: createPeriSandboxAdapter({ binaryPath }),
      stopTimeoutMs: 300,
    });
    const handle = await manager.start({ sandboxId: id });
    await expect(handle.close({ deleteData: true })).rejects.toMatchObject({ code: "stop_incomplete" });
    expect(handle.endpoint()).toBeNull();
    expect(manager.size).toBe(1);
    expect(existsSync(join(root, "delete"))).toBe(false);
    writeFileSync(join(root, "finish"), "");
    await until(() => existsSync(join(root, "confirmed")));
    await handle.close({ deleteData: true });
    expect(existsSync(join(root, "delete"))).toBe(true);
    expect(manager.size).toBe(0);
  });
});

unix("only explicit budgets override native settings and adapter options take precedence", async () => {
  await fixture("console.log(JSON.stringify(ready));", async (binaryPath, root) => {
    const manager = new SandboxManager({
      adapter: createPeriSandboxAdapter({ binaryPath }),
      startupTimeoutMs: 52000,
      stopTimeoutMs: 18000,
    });
    try {
      await manager.start({ sandboxId: id, stopTimeoutMs: 17000, adapterOptions: { startupTimeoutMs: 32000 } });
      const args = JSON.parse(readFileSync(join(root, "run"), "utf8"));
      expect(args.slice(-4)).toEqual(["--startup-timeout-ms", "32000", "--stop-timeout-ms", "17000"]);
    } finally {
      await manager.closeAll();
    }
  });
});

unix("closeAll cancels a pending native launch even with a long adapter timeout", async () => {
  await fixture("", async (binaryPath, root) => {
    const manager = new SandboxManager({ adapter: createPeriSandboxAdapter({ binaryPath }) });
    const pending = manager.start({ sandboxId: id, adapterOptions: { startupTimeoutMs: 90_000 } }).catch((error) => error);
    await until(() => existsSync(join(root, "run")));
    await manager.closeAll();
    expect((await pending).code).toBe("cancelled");
    expect(existsSync(join(root, "closed"))).toBe(true);
    expect(manager.size).toBe(0);
  });
});
