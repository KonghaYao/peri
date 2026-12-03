import { expect, test } from "bun:test";
import { resolve } from "node:path";
import { execFileSync } from "node:child_process";

const dist = resolve(import.meta.dir, "../dist");
const hasDist = await Bun.file(resolve(dist, "index.js")).exists();
const entryTest = hasDist ? test : test.skip;

entryTest("non-sandbox bundles do not reference peri-sandbox, sandbox-runtime or better-sqlite3", async () => {
  for (const file of ["index.js", "portable.js", "view.js", "observe.js"]) {
    const source = await Bun.file(resolve(dist, file)).text();
    expect(source, `${file} must not reference peri-sandbox`).not.toContain("peri-sandbox");
    expect(source, `${file} must not reference sandbox-runtime`).not.toContain("@anthropic-ai/sandbox-runtime");
    expect(source, `${file} must not reference better-sqlite3`).not.toContain("better-sqlite3");
  }
});

entryTest("sandbox bundle exists and exports the public entry", async () => {
  const bundle = resolve(dist, "sandbox.js");
  expect(await Bun.file(bundle).exists()).toBe(true);

  const module = await import(bundle);
  expect(module.SandboxManager).toBeFunction();
  expect(module.createPeriSandboxAdapter).toBeFunction();
  expect(module.SandboxManagerError).toBeFunction();

  const declaration = resolve(dist, "entries/sandbox.d.ts");
  expect(await Bun.file(declaration).exists()).toBe(true);
});

entryTest("sandbox bundle delegates to the binary without bundling an npm runtime", async () => {
  const source = await Bun.file(resolve(dist, "sandbox.js")).text();
  for (const marker of ['from "peri-sandbox"', "better-sqlite3", "@anthropic-ai/sandbox-runtime"])
    expect(source, `sandbox.js must not reference ${marker}`).not.toContain(marker);
});

entryTest("sandbox bundle does not pull in agent or session modules", async () => {
  const source = await Bun.file(resolve(dist, "sandbox.js")).text();
  for (const marker of ["agent/peri-instance", "agent/session", "contracts/acp", "ChatSessionInit", "AcpMcpServer"])
    expect(source, `sandbox.js must not contain ${marker}`).not.toContain(marker);
});


entryTest("Node can import the built package subpath without installing a sandbox runtime", () => {
  execFileSync("node", ["--input-type=module", "-e", `
    import { createPeriSandboxAdapter, SandboxManager } from "@peri-code/sdk/sandbox";
    const manager = new SandboxManager({ adapter: createPeriSandboxAdapter() });
    if (manager.size !== 0) throw new Error("unexpected eager sandbox");
  `], { cwd: resolve(import.meta.dir, "..") });
});

entryTest("the published sandbox types resolve under strict NodeNext", async () => {
  const root = resolve(import.meta.dir, "..");
  const child = Bun.spawn([
    resolve(root, "node_modules/.bin/tsc"), "-p", "tests/tsconfig.sandbox-consumer.json",
  ], { cwd: root, stdout: "inherit", stderr: "inherit" });
  expect(await child.exited).toBe(0);
}, 30_000);
