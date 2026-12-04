import { spawn } from "node:child_process";
import { isAbsolute } from "node:path";
import { AbortRaceError, raceAbort, withDeadline } from "../util/abort.js";
import { DEFAULT_STARTUP_TIMEOUT_MS, DEFAULT_STOP_TIMEOUT_MS } from "./handle.js";
import {
  SandboxManagerError,
  type SandboxAdapter,
  type SandboxAdapterInstance,
  type SandboxManagerErrorCode,
} from "./types.js";

export interface PeriSandboxAdapterOptions {
  /** Rust executable. Defaults to peri-sandbox on PATH. */
  binaryPath?: string;
  settingsPath?: string;
  sandboxesRoot?: string;
  /** Trusted local development only. Never selected automatically. */
  disabledSrt?: boolean;
}

export interface SandboxProfile {
  allowedDomains: string[];
  runtimeReadPaths: string[];
  memoryMax: string;
  tasksMax: number;
  cpuQuota: string;
  vaultCredentialHosts?: string[];
}

export interface PeriSandboxStartOptions {
  workspacePath?: string;
  profileName?: string;
  profile?: SandboxProfile;
  port?: number;
  bashCalls?: number;
  minFreeBytes?: number;
  startupTimeoutMs?: number;
  stopTimeoutMs?: number;
}

const MAX_FRAME = 64 * 1024;

function invalid(message: string): never {
  throw new SandboxManagerError("invalid_options", message);
}

function checkKeys(value: object, allowed: string[]): void {
  if (!value || typeof value !== "object" || Object.keys(value).some((key) => !allowed.includes(key))) {
    invalid(`Expected sandbox options from: ${allowed.join(", ")}.`);
  }
}

function textArg(args: string[], name: string, value?: string): void {
  if (value === undefined) return;
  if (typeof value !== "string" || !value.trim() || value.startsWith("-") || value.includes("\0"))
    invalid(`Invalid value for ${name}.`);
  args.push(name, value);
}

function startArgs(options: PeriSandboxStartOptions): string[] {
  checkKeys(options, [
    "workspacePath", "profileName", "profile", "port", "bashCalls", "minFreeBytes", "startupTimeoutMs", "stopTimeoutMs",
  ]);
  const args: string[] = [];
  textArg(args, "--workspace", options.workspacePath);
  textArg(args, "--profile", options.profileName);
  if (options.profile !== undefined) {
    if (options.profileName !== undefined) invalid("Choose profile or profileName.");
    checkKeys(options.profile, ["allowedDomains", "runtimeReadPaths", "memoryMax", "tasksMax", "cpuQuota", "vaultCredentialHosts"]);
    textArg(args, "--profile-json", JSON.stringify(options.profile));
  }
  for (const [flag, value, min, max] of [
    ["--port", options.port, 0, 65535],
    ["--bash-calls", options.bashCalls, 1, Number.MAX_SAFE_INTEGER],
    ["--min-free-bytes", options.minFreeBytes, 0, Number.MAX_SAFE_INTEGER],
    ["--startup-timeout-ms", options.startupTimeoutMs, 1, 2_147_483_647],
    ["--stop-timeout-ms", options.stopTimeoutMs, 1, 2_147_478_647],
  ] as const) {
    if (value === undefined) continue;
    if (!Number.isSafeInteger(value) || value < min || value > max) invalid(`Invalid value for ${flag}.`);
    args.push(flag, String(value));
  }
  return args;
}

// Never attach raw stdout, stderr, JSON parse errors, or argv to public errors.
// The ready frame carries the bearer and native diagnostics can contain paths.
function nativeFailure(stderr: string, fallback: SandboxManagerErrorCode): SandboxManagerError {
  let code: SandboxManagerErrorCode = fallback;
  try {
    const value = JSON.parse(stderr.trimEnd().split("\n").pop() ?? "").code;
    switch (value) {
      case "invalid_config":
      case "invalid_options": code = "invalid_options"; break;
      case "conflict":
      case "unsupported_environment":
      case "limit_exceeded":
      case "stop_incomplete":
      case "delete_incomplete": code = value; break;
    }
  } catch {
    // A signal or an older executable may leave no structured diagnostic.
  }
  return new SandboxManagerError(code, `Native peri-sandbox failed (${code}). Check the Rust binary and its settings.`);
}

function launch(binary: string, args: string[]) {
  const child = spawn(binary, args, { stdio: "pipe", windowsHide: true });
  let stderr = "";
  child.stderr.setEncoding("utf8").on("data", (part: string) => { stderr = (stderr + part).slice(-MAX_FRAME); });
  // The process can exit before the parent closes the pipe. Its exit status
  // remains authoritative, including a failed worker shutdown.
  child.stdin.on("error", () => {});
  let spawnFailed = false;
  child.once("error", () => { spawnFailed = true; });
  const exited = new Promise<number | null>((resolve) => child.once("close", resolve));
  function failure(fallback: SandboxManagerErrorCode) {
    return spawnFailed
      ? new SandboxManagerError("unsupported_environment", "Cannot launch the Rust peri-sandbox binary. Check binaryPath or PATH.")
      : nativeFailure(stderr, fallback);
  }
  return { child, exited, failure };
}

function parseReady(line: string, sandboxId: string): Omit<SandboxAdapterInstance, "close"> {
  try {
    const { sandboxId: id, workspacePath, mcpUrl, token } = JSON.parse(line);
    const url = new URL(mcpUrl);
    if (id === sandboxId && typeof workspacePath === "string" && isAbsolute(workspacePath)
      && typeof mcpUrl === "string" && url.protocol === "http:" && url.hostname === "127.0.0.1"
      && Number(url.port || "80") > 0 && mcpUrl === `http://127.0.0.1:${url.port || "80"}/mcp`
      && typeof token === "string" && /^[A-Za-z0-9._~+/=-]+$/u.test(token)) {
      return {
        sandboxId,
        workspace: { id: sandboxId, hostPath: workspacePath, runtimePath: workspacePath },
        mcpServer: { type: "http", url: mcpUrl, headers: { Authorization: `Bearer ${token}` } },
      };
    }
  } catch {
    // JSON and URL errors may include the input.
  }
  throw new SandboxManagerError("start_failed", "Invalid native sandbox readiness frame.");
}

function readyFrame(proc: ReturnType<typeof launch>, sandboxId: string) {
  const { child, exited, failure } = proc;
  return new Promise<Omit<SandboxAdapterInstance, "close">>((resolve, reject) => {
    let line = "";
    const read = (chunk: string) => {
      const end = chunk.indexOf("\n");
      line += end < 0 ? chunk : chunk.slice(0, end);
      if (end < 0 && line.length <= MAX_FRAME) return;
      child.stdout.off("data", read).resume();
      try {
        resolve(parseReady(line.length <= MAX_FRAME ? line : "", sandboxId));
      } catch (error) {
        reject(error);
      } finally {
        line = "";
      }
    };
    child.stdout.setEncoding("utf8").on("data", read);
    child.stdout.on("error", () => reject(failure("start_failed")));
    void exited.then(() => reject(failure("start_failed")));
  });
}

async function waitForExit(proc: ReturnType<typeof launch>, timeout: number, code: "stop_incomplete" | "delete_incomplete") {
  try {
    return await withDeadline(proc.exited, timeout, "Native sandbox shutdown");
  } catch {
    // Ask the native supervisor to drain its worker. Killing the supervisor
    // outright could strand that worker. Never claim successful cleanup here.
    proc.child.kill("SIGTERM");
    throw new SandboxManagerError(code, "Native sandbox exit was not confirmed.");
  }
}

/**
 * Explicit local adapter. Rust owns workspace paths, locking, providers, MCP,
 * worker cleanup and deletion. The SDK holds stdin open for the instance lifetime.
 */
export function createPeriSandboxAdapter(
  options: PeriSandboxAdapterOptions = {},
): SandboxAdapter<PeriSandboxStartOptions> {
  checkKeys(options, ["binaryPath", "settingsPath", "sandboxesRoot", "disabledSrt"]);
  const { binaryPath = "peri-sandbox", disabledSrt = false } = options;
  if (typeof binaryPath !== "string" || !binaryPath.trim() || binaryPath.includes("\0") || typeof disabledSrt !== "boolean")
    invalid("Invalid binaryPath or disabledSrt.");
  const common: string[] = [];
  textArg(common, "--settings", options.settingsPath);
  textArg(common, "--sandboxes-root", options.sandboxesRoot);
  function target(id: string): string[] {
    if (!/^sbx_[a-f0-9]{32}$/u.test(id)) invalid("Expected sbx_ followed by 32 lowercase hex digits.");
    return ["--sandbox-id", id, ...common];
  }

  return {
    async start({ sandboxId, options: start = {}, signal, startupTimeoutMs, stopTimeoutMs }) {
      // Explicit adapter overrides tune the worker. The manager independently
      // bounds its own waits and aborts a pending start when its deadline passes.
      const native = {
        ...start,
        startupTimeoutMs: start.startupTimeoutMs ?? startupTimeoutMs,
        stopTimeoutMs: start.stopTimeoutMs ?? stopTimeoutMs,
      };
      const args = ["run", "--stdio", ...target(sandboxId), ...startArgs(native)];
      if (disabledSrt) args.push("--disabled-srt");
      const cancelled = () => new SandboxManagerError("cancelled", "Sandbox start was cancelled.");
      if (signal?.aborted) throw cancelled();
      const proc = launch(binaryPath, args);
      const stopBudget = (native.stopTimeoutMs ?? DEFAULT_STOP_TIMEOUT_MS) + 5_000;
      const startBudget = native.startupTimeoutMs ?? DEFAULT_STARTUP_TIMEOUT_MS;
      async function stop() {
        if (!proc.child.stdin.writableEnded) proc.child.stdin.end();
        return waitForExit(proc, stopBudget, "stop_incomplete");
      }
      try {
        const ready = await withDeadline(raceAbort(readyFrame(proc, sandboxId), signal, "Sandbox start"), startBudget, "Sandbox start");
        if (signal?.aborted) throw cancelled();
        if (proc.child.exitCode !== null || proc.child.signalCode !== null) throw proc.failure("start_failed");
        return {
          ...ready,
          exited: proc.exited.then(() => undefined),
          async close() {
            if (await stop() !== 0) throw proc.failure("stop_incomplete");
          },
        };
      } catch (error) {
        await stop();
        if (error instanceof AbortRaceError) throw cancelled();
        if (error instanceof SandboxManagerError) throw error;
        throw new SandboxManagerError("start_failed", "Native sandbox startup timed out.");
      }
    },
    async deleteData(sandboxId, stopTimeoutMs = DEFAULT_STOP_TIMEOUT_MS) {
      const proc = launch(binaryPath, ["delete", ...target(sandboxId)]);
      proc.child.stdout.resume();
      proc.child.stdin.end();
      if (await waitForExit(proc, stopTimeoutMs, "delete_incomplete") !== 0)
        throw proc.failure("delete_incomplete");
    },
  };
}
