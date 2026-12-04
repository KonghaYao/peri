import { expect, test } from "bun:test";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import type { SandboxMcpHttpConfig } from "../src/entries/sandbox";

// CI supplies the just-built binary. No fallback to an unrelated version on PATH.
const binary = process.env.PERI_SANDBOX_TEST_BIN;
const mode = process.env.PERI_SANDBOX_TEST_SRT ?? "0";
if (mode !== "0" && mode !== "1") throw new Error("PERI_SANDBOX_TEST_SRT must be 0 or 1.");
if (mode === "1" && !binary) throw new Error("Set PERI_SANDBOX_TEST_BIN to test native SRT.");
const disabledSrt = mode === "0";
const integration = binary ? test : test.skip;

async function rpc(config: SandboxMcpHttpConfig, method: string, params: Record<string, unknown>) {
  const version = "2026-07-28";
  const response = await fetch(config.url, {
    method: "POST",
    redirect: "error",
    signal: AbortSignal.timeout(15_000),
    headers: {
      ...config.headers,
      Accept: "application/json, text/event-stream",
      "Content-Type": "application/json",
      "Mcp-Protocol-Version": version,
      "Mcp-Method": method,
      ...(typeof params.name === "string" ? { "Mcp-Name": params.name } : {}),
    },
    body: JSON.stringify({
      jsonrpc: "2.0", id: 1, method,
      params: {
        ...params,
        _meta: {
          "io.modelcontextprotocol/protocolVersion": version,
          "io.modelcontextprotocol/clientInfo": { name: "sdk-integration", version: "1" },
          "io.modelcontextprotocol/clientCapabilities": {},
        },
      },
    }),
  });
  expect(response.status).toBe(200);
  const text = await response.text();
  const frames = response.headers.get("content-type")?.includes("text/event-stream")
    ? text.split("\n").filter((line) => line.startsWith("data:")).map((line) => line.slice(5).trim()).filter(Boolean)
    : [text];
  const reply = frames.map((frame) => JSON.parse(frame)).find((value) => value.id === 1);
  expect(reply?.error).toBeUndefined();
  expect(reply?.result).toBeDefined();
  return reply.result;
}

integration("built SDK uses the Rust worker for MCP, restart, lock ownership and explicit deletion", async () => {
  const { createPeriSandboxAdapter, SandboxManager } = await import("@peri-code/sdk/sandbox");
  const binaryPath = resolve(binary!);
  const root = realpathSync(mkdtempSync(join(tmpdir(), "sdk-native-")));
  const settingsPath = join(root, "settings.json");
  const sandboxesRoot = join(root, "sandboxes");
  const adapter = createPeriSandboxAdapter({ binaryPath, settingsPath, disabledSrt });
  const manager = new SandboxManager({ adapter, adapterOptions: { minFreeBytes: 0 } });
  try {
    execFileSync(binaryPath, ["init", "--settings", settingsPath, "--sandboxes-root", sandboxesRoot]);
    const handle = await manager.start();
    const sandboxId = handle.sandboxId;
    const workspace = join(sandboxesRoot, sandboxId, "workspace");
    expect(handle.workspace?.hostPath).toBe(workspace);
    const first = (await handle.mcpServer()).config;
    expect(JSON.stringify(manager.snapshot()).includes(first.headers.Authorization.slice(7))).toBe(false);
    const listed = await rpc(first, "tools/list", {});
    expect(listed.tools.some((tool: { name: string }) => tool.name === "Read")).toBe(true);
    writeFileSync(join(workspace, "hello.txt"), "native workspace persisted");
    await expect(adapter.deleteData!(sandboxId)).rejects.toMatchObject({ code: "conflict" });
    await handle.stop();
    expect(existsSync(join(workspace, "hello.txt"))).toBe(true);
    await handle.start();
    const second = (await handle.mcpServer()).config;
    expect(second.headers.Authorization === first.headers.Authorization).toBe(false);
    const read = await rpc(second, "tools/call", { name: "Read", arguments: { file_path: "hello.txt" } });
    expect(JSON.stringify(read.content)).toContain("native workspace persisted");
    await handle.close({ deleteData: true });
    expect(existsSync(workspace)).toBe(false);
    await adapter.deleteData!(sandboxId);
  } finally {
    await manager.closeAll();
    rmSync(root, { recursive: true, force: true });
  }
}, 120_000);

integration("Node package consumer keeps a caller-owned workspace on native deletion", () => {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "sdk-node-")));
  const workspace = join(root, "external");
  const settings = join(root, "settings.json");
  const binaryPath = resolve(binary!);
  try {
    mkdirSync(workspace, { mode: 0o700 });
    writeFileSync(join(workspace, "owned.txt"), "owned by caller");
    execFileSync(binaryPath, ["init", "--settings", settings, "--sandboxes-root", join(root, "managed")]);
    execFileSync("node", ["--input-type=module", "-e", `
      import { createPeriSandboxAdapter, SandboxManager } from "@peri-code/sdk/sandbox";
      const [binaryPath, settingsPath, workspacePath] = process.argv.slice(1);
      const disabledSrt = process.env.PERI_SANDBOX_TEST_SRT !== "1";
      const adapter = createPeriSandboxAdapter({ binaryPath, settingsPath, disabledSrt });
      const manager = new SandboxManager({ adapter });
      try {
        const handle = await manager.start({ adapterOptions: { workspacePath, minFreeBytes: 0 } });
        if (handle.workspace?.hostPath !== workspacePath) throw new Error("wrong external workspace");
        await handle.close({ deleteData: true });
      } finally {
        await manager.closeAll();
      }
    `, binaryPath, settings, workspace], { cwd: resolve(import.meta.dir, ".."), timeout: 90_000 });
    expect(readFileSync(join(workspace, "owned.txt"), "utf8")).toBe("owned by caller");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}, 100_000);
