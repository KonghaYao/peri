// Run with PERI_BIN=/path/to/peri bun run check:peri. Without PERI_BIN, Cargo
// launches the workspace host. Set PERI_EXPECT_APPS_RELAY=1 only for a host
// configured with trusted AttachApps, AppOperations and ControlApps grants.
import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import fs from "node:fs/promises";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";

const projectDir = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(projectDir, "../..");
const fixtureServer = path.join(projectDir, "stdio-server.ts");
const tsxLoader = import.meta.resolve("tsx");
const serverId = "official-apps-fixture";
const toolName = "get-time";
const effectiveToolName = `mcp__${serverId}__${toolName}`;
const fixtureToolCallId = "fixture-model-call-1";
const resourceUri = "ui://get-time/mcp-app.html";

interface JsonRpcResponse {
  id?: number;
  method?: string;
  params?: {
    sessionId?: string;
    subject?: { type?: string; toolCall?: { name?: string } };
    options?: { optionId: string }[];
  };
  result?: Record<string, unknown>;
  error?: { code: number; message: string; data?: { kind?: string } };
}

function invariant(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}

function sessionUpdate(message: Record<string, unknown>, sessionId: string) {
  if (message.method !== "session/update") return;
  const params = message.params as { sessionId?: string; update?: Record<string, unknown> } | undefined;
  return params?.sessionId === sessionId ? params.update : undefined;
}

function hasCompletedToolCall(message: Record<string, unknown>, sessionId: string, toolCallId: string) {
  const update = sessionUpdate(message, sessionId);
  return update?.sessionUpdate === "tool_call_update" && update.toolCallId === toolCallId && update.status === "completed";
}

class AcpClient {
  private readonly pending = new Map<
    number,
    { resolve: (response: JsonRpcResponse) => void; reject: (error: Error) => void; timeout: NodeJS.Timeout }
  >();
  private readonly notifications: Record<string, unknown>[] = [];
  private readonly waiters: Array<{
    predicate: (message: Record<string, unknown>) => boolean;
    resolve: (message: Record<string, unknown>) => void;
    timeout: NodeJS.Timeout;
  }> = [];
  private readonly lines: readline.Interface;
  private stderr = "";
  fixtureSession?: string;

  constructor(readonly process: ChildProcessWithoutNullStreams) {
    process.stderr.on("data", (chunk) => {
      this.stderr += String(chunk);
    });
    this.lines = readline.createInterface({ input: process.stdout });
    this.lines.on("line", (line) => {
      let response: JsonRpcResponse;
      try {
        response = JSON.parse(line) as JsonRpcResponse;
      } catch {
        return;
      }
      // Reverse requests and local requests have independent ID spaces.
      if (response.method === "session/request_permission" && response.id !== undefined) {
        const params = response.params;
        const allowed = this.fixtureSession && params?.sessionId === this.fixtureSession
          && params.subject?.type === "tool_call" && params.subject.toolCall?.name === effectiveToolName
          && params.options?.some((choice) => choice.optionId === "allow_once");
        const outcome = { outcome: "selected", optionId: allowed ? "allow_once" : "reject_once" };
        this.process.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: response.id, result: { outcome } }) + "\n");
        return;
      }
      if (typeof response.id !== "number") {
        const notification = response as Record<string, unknown>;
        this.notifications.push(notification);
        for (let index = this.waiters.length - 1; index >= 0; index -= 1) {
          const waiter = this.waiters[index];
          if (!waiter.predicate(notification)) continue;
          clearTimeout(waiter.timeout);
          this.waiters.splice(index, 1);
          waiter.resolve(notification);
        }
        return;
      }
      const pending = this.pending.get(response.id);
      if (!pending) return;
      clearTimeout(pending.timeout);
      this.pending.delete(response.id);
      pending.resolve(response);
    });
    process.once("exit", (code, signal) => {
      const error = new Error(`Peri exited: code=${String(code)} signal=${String(signal)}\n${this.stderr}`);
      for (const pending of this.pending.values()) {
        clearTimeout(pending.timeout);
        pending.reject(error);
      }
      this.pending.clear();
    });
  }

  request(id: number, method: string, params: unknown): Promise<JsonRpcResponse> {
    const response = new Promise<JsonRpcResponse>((resolve, reject) => {
      const timeout = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`timed out waiting for ACP response ${id}\n${this.stderr}`));
      }, 120_000);
      this.pending.set(id, { resolve, reject, timeout });
    });
    this.process.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
    return response;
  }

  waitForNotification(
    predicate: (message: Record<string, unknown>) => boolean,
    description: string,
  ): Promise<Record<string, unknown>> {
    const existing = this.notifications.find(predicate);
    if (existing) return Promise.resolve(existing);
    return new Promise((resolve, reject) => {
      const timeout = setTimeout(() => {
        const index = this.waiters.findIndex((waiter) => waiter.resolve === resolve);
        if (index >= 0) this.waiters.splice(index, 1);
        reject(new Error(`timed out waiting for ${description}\n${this.stderr}`));
      }, 120_000);
      this.waiters.push({ predicate, resolve, timeout });
    });
  }

  close() {
    this.lines.close();
    this.process.stdin.end();
    this.process.kill("SIGTERM");
  }
}

async function startModelServer() {
  let calls = 0;
  const server = http.createServer((request, response) => {
    if (request.method !== "POST" || request.url !== "/v1/chat/completions") {
      response.writeHead(404).end();
      return;
    }
    let body = "";
    request.setEncoding("utf8").on("data", (chunk) => { body += chunk; });
    request.on("end", () => {
      // The title helper may run before the first tool-enabled prompt.
      const { tools } = JSON.parse(body) as { tools?: unknown[] };
      const mainTurn = Boolean(tools?.length);
      if (mainTurn) calls += 1;
      response.writeHead(200, {
        "content-type": "text/event-stream",
        "cache-control": "no-cache",
        connection: "keep-alive",
      });
      const chunk =
        mainTurn && calls === 1
          ? {
              id: "fixture-model-tool-call",
              choices: [
                {
                  delta: {
                    tool_calls: [
                      {
                        index: 0,
                        id: fixtureToolCallId,
                        function: { name: effectiveToolName, arguments: "{}" },
                      },
                    ],
                  },
                  finish_reason: "tool_calls",
                },
              ],
            }
          : {
              id: "fixture-model-complete",
              choices: [{ delta: { content: "fixture complete" }, finish_reason: "stop" }],
            };
      response.write(`data: ${JSON.stringify(chunk)}\n\n`);
      response.end("data: [DONE]\n\n");
    });
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const address = server.address();
  invariant(address && typeof address === "object", "mock model server did not bind a TCP port");
  return {
    baseUrl: `http://127.0.0.1:${address.port}/v1`,
    calls: () => calls,
    close: () => new Promise<void>((resolve, reject) => server.close((error) => (error ? reject(error) : resolve()))),
  };
}

async function writeWorkspace(workspace: string, modelBaseUrl: string) {
  const settingsPath = path.join(workspace, "settings.json");
  await fs.writeFile(
    settingsPath,
    JSON.stringify({
      config: {
        active_alias: "sonnet",
        providers: [
          {
            id: "fixture-model",
            type: "openai",
            apiKey: "fixture-not-a-secret",
            baseUrl: modelBaseUrl,
            models: { sonnet: "fixture-model" },
          },
        ],
        profiles: {
          sonnet: { provider: "fixture-model", model: "fixture-model", effort: "medium", max_tokens: 1024 },
        },
      },
    }),
  );
  return settingsPath;
}

function startPeri(workspace: string, settingsPath: string, appsEnabled: boolean) {
  const env = { ...process.env };
  if (env.PERI_BIN) env.HOME = workspace;
  if (appsEnabled) env.PERI_MCP_APPS = "";
  else delete env.PERI_MCP_APPS;
  delete env.ANTHROPIC_API_KEY;
  delete env.OPENAI_API_KEY;
  const child = spawn(
    env.PERI_BIN || "bash",
    [
      ...(env.PERI_BIN ? [] : ["scripts/cargo-rmcp-patched.sh", "run", "--locked", "-q", "-p", "peri-tui", "--bin", "peri", "--"]),
      "--config-file",
      settingsPath,
      "--db-path",
      path.join(workspace, "sessions.sqlite"),
      "acp",
      "--cwd",
      workspace,
    ],
    { cwd: repoRoot, env, stdio: ["pipe", "pipe", "pipe"] },
  );
  return new AcpClient(child);
}

function expectResult(response: JsonRpcResponse, context: string): Record<string, unknown> {
  invariant(response.result, `${context} failed: ${JSON.stringify(response.error)}`);
  return response.result;
}

async function initialize(client: AcpClient, id: number, name: string) {
  const result = expectResult(await client.request(id, "initialize", {
    protocolVersion: 2,
    capabilities: { _meta: { "peri.extensions": true } },
    info: { name, version: "1.0.0" },
  }), "initialize");
  const capabilities = result.capabilities as { _meta?: Record<string, unknown> } | undefined;
  invariant(result.protocolVersion === 2, "Peri did not negotiate ACP v2");
  invariant(capabilities?._meta?.["peri.extensions"] === true, "Peri MCP Apps require Peri extensions");
  return capabilities._meta["peri.mcpApps"];
}

async function runEnabledProbe(workspace: string, settingsPath: string) {
  const client = startPeri(workspace, settingsPath, true);
  try {
    invariant(await initialize(client, 1, "mcp-apps-e2e"), "Peri is missing the MCP Apps capability");
    const session = expectResult(await client.request(2, "session/new", {
      cwd: workspace,
      mcpServers: [{ name: serverId, type: "stdio", command: process.execPath, args: ["--import", tsxLoader, fixtureServer] }],
    }), "session/new");
    const sessionId = session.sessionId;
    invariant(typeof sessionId === "string", "session/new did not return sessionId");

    client.fixtureSession = sessionId;
    await new Promise((resolve) => setTimeout(resolve, 2_000));
    const accepted = expectResult(await client.request(3, "session/prompt", {
      sessionId,
      prompt: [{ type: "text", text: "Call the MCP Apps fixture tool exactly once." }],
    }), "session/prompt");
    invariant(typeof accepted.messageId === "string", "ACP v2 prompt acknowledgement is missing messageId");
    const startedMessage = await client.waitForNotification(
      (message) => {
        const update = sessionUpdate(message, sessionId);
        return update?.sessionUpdate === "tool_call_update" && update.title === effectiveToolName;
      },
      "canonical MCP ToolCallUpdate notification",
    );
    const observedToolCallId = sessionUpdate(startedMessage, sessionId)?.toolCallId;
    invariant(typeof observedToolCallId === "string", "ToolCall notification did not expose toolCallId");
    invariant(
      observedToolCallId === fixtureToolCallId,
      "ACP wire changed the model toolCallId",
    );
    await client.waitForNotification(
      (message) => hasCompletedToolCall(message, sessionId, observedToolCallId),
      "completed canonical MCP ToolCallUpdate notification",
    );
    await client.waitForNotification((message) => {
      const update = sessionUpdate(message, sessionId);
      return update?.sessionUpdate === "state_update" && update.state === "idle" && update.stopReason === "end_turn";
    }, "ACP v2 foreground completion");

    let requestId = 4;
    async function apps(method: string, params: Record<string, unknown> = {}) {
      const rpc = "peri/mcp/apps/" + method;
      return expectResult(await client.request(requestId++, rpc, { sessionId, ...params }), rpc);
    }
    // Retry with the same sequence and operation to join the admitted request.
    async function execute(method: "request" | "rerun", params: Record<string, unknown>) {
      const deadline = Date.now() + 30_000;
      for (;;) {
        const result = await apps(method, params);
        invariant(result.outcome, "Apps request rejected: " + JSON.stringify(result.verdict));
        if (result.outcome !== "pending") return result.outcome as {
          resourcesRead?: { resources: unknown[] };
          toolsCall?: Record<string, unknown>;
        };
        invariant(Date.now() < deadline, "MCP Apps execution timed out");
        await new Promise((resolve) => setTimeout(resolve, 20));
      }
    }

    const listed = await apps("list");
    const descriptors = listed.descriptors as Array<{
      appId: string; serverId: string; resourceUri: string; instantiatingTool: string;
      model: { toolCallId?: string; invocationId: string }; attachments: unknown[];
    }>;
    const descriptor = descriptors.find((app) => app.model.toolCallId === observedToolCallId && app.serverId === serverId);
    invariant(descriptor?.instantiatingTool === toolName, "No matching MCP Apps record for the model tool call");
    invariant(descriptor.resourceUri === resourceUri, "App descriptor changed the resource URI");
    const { appId } = descriptor;
    const attach = await client.request(requestId++, "peri/mcp/apps/attach", {
      sessionId, appId, clientViewId: "fixture-view",
    });
    // Stock stdio has no SessionAuthorizationPort. A deployment that injects
    // trusted grants can opt into the full relay assertions with its own binary.
    if (process.env.PERI_EXPECT_APPS_RELAY !== "1") {
      invariant(attach.error?.data?.kind === "entitlement_denied",
        "Stock stdio must deny attachment without a trusted session grant");
      const after = (await apps("list")).descriptors as typeof descriptors;
      invariant(after.find((item) => item.appId === appId)?.attachments.length === 0,
        "Denied attach created a live attachment");
      expectResult(await client.request(requestId++, "session/close", { sessionId }), "session/close");
      return { sessionId, appId, attach: attach.error.data.kind };
    }
    const attached = expectResult(attach, "peri/mcp/apps/attach");
    const { attachmentId, connectionEpoch: epoch, nextSeq } = attached.attachment as {
      attachmentId: string; connectionEpoch: number; nextSeq: number;
    };
    invariant(attachmentId && Number.isSafeInteger(nextSeq), "Missing MCP Apps attachment identity");
    const resource = await execute("request", {
      attachmentId, epoch, seq: nextSeq, operation: { method: "resources/read", uri: resourceUri },
    });
    const resources = resource.resourcesRead?.resources;
    invariant(Array.isArray(resources) && resources.length === 1, "resource relay did not preserve contents[]");
    const html = resources[0] as Record<string, unknown>;
    invariant(html.uri === resourceUri, "resource relay changed uri");
    invariant(html.mimeType === "text/html;profile=mcp-app", "resource relay changed MIME");
    invariant(typeof html.text === "string" && html.text.includes("<!DOCTYPE html>"), "resource relay lost HTML text");
    const resourceMeta = html._meta as { ui?: { csp?: { connectDomains?: unknown[]; resourceDomains?: unknown[] } } };
    invariant(resourceMeta.ui?.csp?.connectDomains?.length === 0, "resource relay lost _meta.ui.csp.connectDomains");
    invariant(resourceMeta.ui?.csp?.resourceDomains?.length === 0, "resource relay lost _meta.ui.csp.resourceDomains");

    const app = await execute("request", {
      attachmentId, epoch, seq: nextSeq + 1, operation: { method: "tools/call", name: toolName, arguments: {} },
    });
    const result = app.toolsCall;
    invariant(result?.kind === "completed", "App tools/call failed: " + JSON.stringify(result));
    invariant(result.isError !== true, "App tools/call returned isError=true");
    const content = result.content;
    invariant(Array.isArray(content) && content.length === 1, "App tools/call lost content[]");
    invariant(
      (content[0] as { type?: string; text?: string }).type === "text" &&
        typeof (content[0] as { text?: string }).text === "string",
      "App tools/call lost text fallback",
    );
    const structured = result.structuredContent as { iso?: string } | undefined;
    invariant(typeof structured?.iso === "string" && !Number.isNaN(Date.parse(structured.iso)), "App tools/call lost structuredContent.iso");
    invariant(
      (result._meta as { fixture?: string } | undefined)?.fixture === "peri-mcp-apps",
      "App tools/call lost result _meta",
    );
    // Host reruns have their own namespace and never synthesize model updates.
    const host = listed.hostNamespace as { namespace: string; nextSeq: number };
    const rerun = await execute("rerun", {
      hostNamespace: host.namespace, seq: host.nextSeq, sourceInvocationRef: descriptor.model.invocationId, arguments: {},
    });
    invariant(rerun.toolsCall?.kind === "completed" && rerun.toolsCall.isError !== true,
      "Host rerun failed: " + JSON.stringify(rerun.toolsCall));
    invariant((await apps("detach", { attachmentId, epoch })).verdict === "detached", "App did not detach");
    invariant((await apps("close", { appId })).verdict === "closed", "App did not close");
    expectResult(await client.request(requestId++, "session/close", { sessionId }), "session/close");
    return { sessionId, appId, attachmentId, resourceCount: resources.length };
  } finally {
    client.close();
  }
}

async function runDisabledProbe(workspace: string, settingsPath: string) {
  const client = startPeri(workspace, settingsPath, false);
  try {
    const capability = await initialize(client, 10, "mcp-apps-disabled-check");
    invariant(!capability, "Disabled MCP Apps were advertised");
    const listed = await client.request(11, "peri/mcp/apps/list", { sessionId: "disabled" });
    invariant(listed.error?.data?.kind === "capability_disabled", "missing PERI_MCP_APPS did not disable relay");
    return listed.error.data.kind;
  } finally {
    client.close();
  }
}

const workspace = await fs.mkdtemp(path.join(os.tmpdir(), "peri-mcp-apps-e2e-"));
const model = await startModelServer();
try {
  const settingsPath = await writeWorkspace(workspace, model.baseUrl);
  const success = await runEnabledProbe(workspace, settingsPath);
  invariant(model.calls() >= 2, "canonical session/prompt did not execute the model/tool loop");
  const disabledProbe = await runDisabledProbe(workspace, settingsPath);
  process.stdout.write(JSON.stringify({ ok: true, ...success, modelCalls: model.calls(), disabledProbe }, null, 2) + "\n");
} finally {
  await model.close();
  await fs.rm(workspace, { recursive: true, force: true });
}
