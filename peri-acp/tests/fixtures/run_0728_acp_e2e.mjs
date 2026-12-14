#!/usr/bin/env node
// Real `peri acp` acceptance driver for MCP 2026-07-28 elicitation.
// Usage: node run_0728_acp_e2e.mjs <scenario> [--json]
// Scenarios: form_accept_true | form_accept_false | form_decline | form_cancel |
//   url_accept | url_cancel | mrtr_two_rounds | mrtr_parallel | plain_tool |
//   no_interaction_host | legacy_handshake | ask_user_question
//
// The driver spawns the production `peri acp` binary, connects the repository's
// 0728 MCP fixture through the project `.mcp.json`, and answers ACP
// `elicitation/create` requests exactly like a client would.

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { setTimeout as delay } from "node:timers/promises";

const scenario = process.argv[2] ?? "form_accept_true";
const repoRoot = process.env.PERI_REPO_ROOT ?? process.cwd();
const periBin = process.env.PERI_BIN ?? path.join(repoRoot, "target/debug/peri");
const toolCalls =
  scenario === "mrtr_two_rounds"
    ? [{ name: "double_round", arguments: { action: "deploy" } }]
    : scenario === "mrtr_parallel"
      ? [
          { name: "parallel_probe", arguments: { action: "a" } },
          { name: "parallel_probe", arguments: { action: "b" } },
        ]
      : scenario === "plain_tool" || scenario === "legacy_handshake"
        ? [{ name: "plain_echo", arguments: { action: "deploy" } }]
        : scenario === "no_interaction_host"
          ? [
              { name: "plain_echo", arguments: { action: "deploy" } },
              { name: "request_approval", arguments: { action: "deploy" } },
            ]
          : scenario === "ask_user_question"
            ? [
                {
                  name: "AskUserQuestion",
                  arguments: {
                    questions: [
                      {
                        question: "Deploy where?",
                        header: "Target",
                        multiSelect: false,
                        options: [{ label: "Edge" }, { label: "Cloud" }],
                      },
                    ],
                  },
                },
              ]
            : [
              {
                name:
                  scenario === "url_accept" || scenario === "url_cancel"
                    ? "authorize"
                    : "request_approval",
                arguments: { action: "deploy" },
              },
            ];
const fixtureServer = path.join(
  repoRoot,
  "peri-acp/tests/fixtures/elicitation_0728_server.mjs",
);
const mockModel = path.join(
  repoRoot,
  "peri-acp/tests/fixtures/mock_openai_model.mjs",
);

const temp = fs.mkdtempSync(path.join(os.tmpdir(), "peri-0728-e2e-"));
const home = path.join(temp, "home");
const workspace = path.join(temp, "workspace");
fs.mkdirSync(path.join(home, ".peri"), { recursive: true });
fs.mkdirSync(workspace, { recursive: true });
const mcpState = path.join(temp, "mcp-state.jsonl");
const modelLog = path.join(temp, "model.jsonl");
const acpLog = path.join(temp, "acp.log");
const authFile = path.join(temp, "authorized.flag");

const report = {
  scenario,
  temp,
  timeline: [],
  elicitations: [],
  acpRequests: [],
  acpErrors: [],
  mcp: { transport_calls: 0, executions: 0, calls: [] },
  model: [],
  prompt: null,
  pass: false,
  reasons: [],
};
const note = (event, detail = {}) => {
  report.timeline.push({ at: new Date().toISOString(), event, ...detail });
};

function redactUrl(url) {
  try {
    const parsed = new URL(url);
    return `${parsed.origin}${parsed.pathname}`;
  } catch {
    return "<invalid-url>";
  }
}

// Attach before the first await so even spawn errors and short-lived peers have a close result.
function trackChild(child) {
  const closed = new Promise((resolve) => child.once("close", (code, signal) => resolve({ code, signal })));
  return { child, closed };
}

async function stopChild({ child, closed }, endInput = false) {
  let term;
  let forcedSignal;
  const signalChild = (signal) => {
    if (child.kill(signal)) forcedSignal = signal;
  };
  // Match the stdio ACP harness: allow 15 s after EOF, then 5 s after SIGTERM.
  const graceMs = endInput ? 15_000 : 0;
  const kill = setTimeout(() => signalChild("SIGKILL"), graceMs + 5000);
  try {
    if (endInput) {
      child.stdin.end();
      term = setTimeout(() => signalChild("SIGTERM"), graceMs);
    } else {
      child.kill("SIGTERM");
    }
    const status = await closed;
    return { ...status, forcedSignal };
  } finally {
    clearTimeout(term);
    clearTimeout(kill);
  }
}

async function startMockModel() {
  const model = trackChild(spawn(process.execPath, [mockModel], {
    env: {
      ...process.env,
      MOCK_MODEL_PORT: "0",
      MOCK_MODEL_LOG: modelLog,
      MOCK_TOOL_CALLS: JSON.stringify(toolCalls),
    },
    stdio: ["ignore", "pipe", "pipe"],
  }));
  const lines = readline.createInterface({ input: model.child.stdout });
  let timer;
  try {
    const port = await new Promise((resolve, reject) => {
      timer = setTimeout(() => reject(new Error("mock model did not start")), 10_000);
      model.child.once("error", reject);
      lines.on("line", (line) => {
        const match = /^MOCK_MODEL_PORT=(\d+)$/.exec(line);
        if (match) resolve(Number(match[1]));
      });
      model.closed.then(({ code, signal }) => reject(new Error(`mock model closed: ${signal ?? code}`)));
    });
    return { ...model, port };
  } catch (error) {
    await stopChild(model);
    throw error;
  } finally {
    clearTimeout(timer);
    lines.close();
  }
}

function startAuthServer() {
  const server = http.createServer((req, res) => {
    if (req.url?.startsWith("/authorize")) {
      res.writeHead(200, { "content-type": "text/html; charset=utf-8" });
      res.end(`<!doctype html><meta charset="utf-8">
<title>Peri authorization fixture</title>
<h1>External authorization</h1>
<p>This local page simulates the browser callback.</p>
<script>setTimeout(() => { location.href = "/callback"; }, 150);</script>`);
      return;
    }
    if (req.url?.startsWith("/callback")) {
      fs.writeFileSync(authFile, "authorized\n");
      note("browser_callback", { path: "/callback" });
      res.writeHead(200, { "content-type": "text/plain; charset=utf-8" });
      res.end("authorized\n");
      return;
    }
    res.writeHead(404);
    res.end("not found\n");
  });
  return new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      resolve({ server, port: address.port });
    });
  });
}

function writeConfig(port, authPort) {
  fs.writeFileSync(
    path.join(home, ".peri", "settings.json"),
    JSON.stringify(
      {
        config: {
          active_alias: "opus",
          providers: [
            {
              id: "fixture",
              type: "openai",
              apiKey: "fixture-key",
              baseUrl: `http://127.0.0.1:${port}/v1`,
              models: { opus: "fixture-model" },
            },
          ],
          profiles: {
            opus: { provider: "fixture", model: "fixture-model", max_tokens: 2048 },
          },
        },
      },
      null,
      2,
    ),
  );
  fs.writeFileSync(
    path.join(workspace, ".mcp.json"),
    JSON.stringify(
      {
        mcpServers: {
          elicit_fixture: {
            command: process.execPath,
            args: [fixtureServer],
            env: {
              MCP_STATE_LOG: mcpState,
              MCP_AUTH_FILE: authFile,
              MCP_AUTH_URL: `http://127.0.0.1:${authPort}/authorize`,
              ...(scenario === "legacy_handshake" ? { MCP_LEGACY: "1" } : {}),
            },
            system_mcp: true,
            system_mcp_tools: [
              "request_approval",
              "authorize",
              "double_round",
              "parallel_probe",
              "plain_echo",
            ],
            system_mcp_timeout: 10000,
          },
        },
      },
      null,
      2,
    ),
  );
}

function spawnPeri() {
  const child = spawn(periBin, ["acp"], {
    cwd: workspace,
    env: {
      ...process.env,
      HOME: home,
      PERI_ASK_USER_TIMEOUT_SECS: "30",
      RUST_LOG: "info",
    },
    stdio: ["pipe", "pipe", "pipe"],
  });
  const logStream = fs.createWriteStream(acpLog);
  child.stderr.pipe(logStream);
  return trackChild(child);
}

function createRpc(child) {
  let nextId = 1;
  const pending = new Map();
  let turn;
  let transportError;
  function disconnect(error) {
    transportError ??= error;
    turn?.reject(transportError);
    for (const waiter of pending.values()) waiter.reject(transportError);
    pending.clear();
  }
  child.on("error", disconnect);
  child.stdin.on("error", disconnect);
  child.once("close", (code, signal) => disconnect(new Error(`ACP closed: ${signal ?? code}`)));
  const rl = readline.createInterface({ input: child.stdout });

  rl.on("line", async (line) => {
    let message;
    try {
      message = JSON.parse(line);
    } catch {
      report.acpErrors.push({ kind: "non_json", line: line.slice(0, 500) });
      return;
    }
    if (!message || message.jsonrpc !== "2.0" ||
        (message.method === undefined ? message.id === undefined : typeof message.method !== "string")) {
      report.acpErrors.push({ kind: "invalid_rpc_message", line: line.slice(0, 500) });
      return;
    }
    if (message.id !== undefined && message.method === undefined) {
      const waiter = pending.get(message.id);
      if (!waiter) {
        report.acpErrors.push({ kind: "unexpected_response", id: message.id });
        return;
      }
      pending.delete(message.id);
      if (Object.hasOwn(message, "result") === Object.hasOwn(message, "error")) {
        waiter.reject(new Error(`invalid ACP response for id ${message.id}`));
      } else if (Object.hasOwn(message, "error")) {
        waiter.reject(new Error(JSON.stringify(message.error)));
      } else {
        waiter.resolve(message.result);
      }
      return;
    }
    if (message.id !== undefined && message.method) {
      try {
        await handleServerRequest(message);
      } catch (error) {
        report.acpErrors.push({ kind: "driver_error", error: String(error) });
        disconnect(error);
      }
      return;
    }
    if (message.method) {
      note("acp_notification", {
        method: message.method,
        update: message.params?.update?.sessionUpdate ?? null,
      });
      if (message.method === "session/update") {
        const update = message.params?.update ?? {};
        if (turn && message.params?.sessionId === turn.sessionId && update.sessionUpdate === "state_update") {
          if (update.state === "running" || update.state === "requires_action") turn.started = true;
          if (update.state === "idle" && turn.started) turn.resolve(update.stopReason);
        }
        if (update.sessionUpdate === "tool_call_update") {
          report.timeline.push({
            at: new Date().toISOString(),
            event: "tool_call_update",
            toolCallId: update.toolCallId,
            status: update.status,
            content: update.content ?? null,
          });
        }
      }
    }
  });

  let authState = "idle";
  let authPromise = null;

  async function handleServerRequest(message) {
    report.acpRequests.push({
      method: message.method,
      params: message.params,
    });
    if (message.method === "session/request_permission") {
      rpc.respond(message.id, {
        outcome: { outcome: "selected", optionId: "allow_once" },
      });
      return;
    }
    if (message.method === "elicitation/create") {
      if (scenario === "no_interaction_host") {
        report.acpErrors.push({
          kind: "non_interactive_client",
          method: message.method,
        });
        rpc.respondError(message.id, -32601, "elicitation is not supported");
        return;
      }
      const params = message.params ?? {};
      const isUrl = params.mode === "url";
      const entry = {
        at: new Date().toISOString(),
        mode: params.mode,
        sessionId: params.sessionId,
        elicitationId: params.elicitationId ?? null,
        server: params._meta?.["io.peri/mcpElicitation"]?.server ?? null,
        tool: params._meta?.["io.peri/mcpElicitation"]?.tool ?? null,
        url: isUrl ? redactUrl(params.url) : null,
      };
      report.elicitations.push(entry);
      note("elicitation_create", entry);

      if (isUrl) {
        if (scenario === "url_cancel") {
          rpc.respond(message.id, { action: "cancel" });
          return;
        }
        if (authState === "pending") {
          // The external browser flow is still running: hold the repeated
          // requirement instead of accepting it blindly.
          await authPromise;
          rpc.respond(message.id, { action: "accept" });
          return;
        }
        rpc.respond(message.id, { action: "accept" });
        if (authState === "idle") {
          authState = "pending";
          authPromise = new Promise((resolve) => {
            const callback = new URL("/callback", params.url);
            const request = http.get(
              {
                hostname: callback.hostname,
                port: callback.port,
                path: callback.pathname,
              },
              (response) => {
                response.resume();
                note("browser_callback", { status: response.statusCode });
                authState = "done";
                resolve();
              },
            );
            request.on("error", (error) => {
              note("browser_callback_error", { error: String(error) });
              authState = "done";
              resolve();
            });
          });
        }
        return;
      }

      if (scenario === "ask_user_question") {
        rpc.respond(message.id, {
          action: "accept",
          content: { ask_user_question_0: "Edge" },
        });
        return;
      }
      const content = { approve: true, note: "fixture note" };
      const formMessage = params.message ?? "";
      if (scenario === "mrtr_parallel") {
        if (formMessage.includes("Approve a")) {
          rpc.respond(message.id, {
            action: "accept",
            content: { approve: true, note: "a" },
          });
        } else {
          rpc.respond(message.id, { action: "cancel" });
        }
        return;
      }
      if (scenario === "mrtr_two_rounds") {
        rpc.respond(message.id, { action: "accept", content });
        return;
      }
      switch (scenario) {
        case "form_accept_true":
          rpc.respond(message.id, { action: "accept", content });
          break;
        case "form_accept_false":
          rpc.respond(message.id, {
            action: "accept",
            content: { approve: false, note: "fixture note" },
          });
          break;
        case "form_decline":
          rpc.respond(message.id, { action: "decline" });
          break;
        case "form_cancel":
          rpc.respond(message.id, { action: "cancel" });
          break;
        default:
          rpc.respond(message.id, { action: "decline" });
      }
      return;
    }
    report.acpErrors.push({
      kind: "unhandled_request",
      method: message.method,
      params: message.params,
    });
    rpc.respondError(message.id, -32601, `unsupported: ${message.method}`);
  }

  const rpc = {
    // PromptResponse acknowledges insertion. Its frame can arrive on either
    // side of the state updates, so observe this session before writing.
    async prompt(sessionId, prompt) {
      let timer;
      const idle = new Promise((resolve, reject) => {
        turn = { sessionId, started: false, resolve, reject };
        timer = setTimeout(() => reject(new Error("timeout waiting for idle state")), 60_000);
      });
      try {
        const receipt = rpc.request("session/prompt", { sessionId, prompt }).then((result) => {
          if (typeof result?.messageId !== "string" || !result.messageId) {
            throw new Error("session/prompt returned no messageId");
          }
          note("prompt_response", { messageId: result.messageId });
          return result;
        });
        const [response, stopReason] = await Promise.all([receipt, idle]);
        if (stopReason !== "end_turn") throw new Error(`unexpected idle stop reason: ${stopReason}`);
        return { messageId: response.messageId, stopReason };
      } finally {
        clearTimeout(timer);
        turn = undefined;
      }
    },
    request(method, params, timeoutMs = 60_000) {
      if (transportError) return Promise.reject(transportError);
      const id = nextId++;
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
          pending.delete(id);
          reject(new Error(`timeout waiting for ${method}`));
        }, timeoutMs);
        pending.set(id, {
          resolve: (value) => {
            clearTimeout(timer);
            resolve(value);
          },
          reject: (error) => {
            clearTimeout(timer);
            reject(error);
          },
        });
        child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
      });
    },
    respond(id, result) {
      child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, result })}\n`);
    },
    respondError(id, code, message) {
      child.stdin.write(
        `${JSON.stringify({ jsonrpc: "2.0", id, error: { code, message } })}\n`,
      );
    },
  };
  return rpc;
}

function mcpRecords() {
  if (!fs.existsSync(mcpState)) return [];
  return fs
    .readFileSync(mcpState, "utf8")
    .split("\n")
    .filter(Boolean)
    .flatMap((line) => {
      try {
        return [JSON.parse(line)];
      } catch {
        return [];
      }
    });
}

async function main() {
  const model = await startMockModel();
  let auth;
  let peer;
  try {
    auth = await startAuthServer();
    writeConfig(model.port, auth.port);
    note("fixture_ready", { modelPort: model.port, authPort: auth.port });
    peer = spawnPeri();
    const rpc = createRpc(peer.child);
    const init = await rpc.request("initialize", {
      protocolVersion: 2,
      capabilities: scenario === "no_interaction_host" ? {} : { elicitation: { form: {}, url: {} } },
      info: { name: "peri-0728-e2e", version: "1.0.0" },
    });
    if (init?.protocolVersion !== 2 || !init.info?.name || !init.info?.version) {
      throw new Error("initialize did not negotiate ACP v2 with agent info");
    }
    note("acp_initialize", { protocolVersion: init.protocolVersion });

    const session = await rpc.request("session/new", {
      cwd: workspace,
      mcpServers: [],
    });
    const sessionId = session?.sessionId;
    if (typeof sessionId !== "string" || !sessionId) throw new Error("session/new returned no sessionId");
    note("session_new", { sessionId });

    // AskUserQuestion is built in and has no dependency on the external MCP server.
    if (scenario !== "ask_user_question") {
      const deadline = performance.now() + 20_000;
      while (!mcpRecords().some((record) => record.event === "tools_listed")) {
        if (peer.child.exitCode !== null || peer.child.signalCode !== null) {
          throw new Error("ACP exited before the fixture answered tools/list");
        }
        if (performance.now() >= deadline) throw new Error("timeout waiting for fixture tools/list");
        await delay(50);
      }
    }

    report.prompt = await rpc.prompt(sessionId, [{ type: "text", text: "run the fixture tool" }]);
    await rpc.request("session/close", { sessionId });
  } catch (error) {
    report.acpErrors.push({ kind: "driver_error", error: String(error) });
  } finally {
    try {
      if (peer) {
        const { code, signal, forcedSignal } = await stopChild(peer, true);
        if (code !== 0 || signal || forcedSignal) {
          const status = forcedSignal ? `forced ${forcedSignal}` : signal ?? code;
          report.acpErrors.push({ kind: "driver_error", error: `ACP shutdown failed: ${status}` });
        }
      }
    } finally {
      await Promise.all([
        auth && new Promise((resolve) => auth.server.close(resolve)),
        stopChild(model),
      ]);
    }
  }

  const records = mcpRecords();
  const calls = records.filter((record) => record.event === "tools_call");
  const executions = records.filter((record) => record.event === "execution");
  report.mcp = {
    transport_calls: calls.length,
    executions: executions.length,
    calls,
    executions_detail: executions,
  };
  report.model = fs.existsSync(modelLog)
    ? fs
        .readFileSync(modelLog, "utf8")
        .split("\n")
        .filter(Boolean)
        .flatMap((line) => {
          try {
            return [JSON.parse(line)];
          } catch {
            return [];
          }
        })
    : [];

  const scenarioChecks = {
    form_accept_true: () =>
      report.mcp.transport_calls === 2 &&
      report.mcp.executions === 1 &&
      calls[1]?.inputResponses?.approval?.action === "accept" &&
      calls[1]?.inputResponses?.approval?.content?.approve === true &&
      calls[1]?.inputResponses?.approval?.content?.note === "fixture note",
    form_accept_false: () =>
      report.mcp.transport_calls === 2 &&
      report.mcp.executions === 1 &&
      calls[1]?.inputResponses?.approval?.action === "accept" &&
      calls[1]?.inputResponses?.approval?.content?.approve === false,
    form_decline: () =>
      report.mcp.transport_calls === 2 &&
      report.mcp.executions === 1 &&
      calls[1]?.inputResponses?.approval?.action === "decline",
    form_cancel: () =>
      report.mcp.transport_calls === 2 &&
      report.mcp.executions === 1 &&
      calls[1]?.inputResponses?.approval?.action === "cancel",
    url_accept: () =>
      report.mcp.transport_calls >= 2 &&
      report.mcp.executions === 1 &&
      executions.some((record) => record.structured?.receipt === "receipt-001") &&
      calls.every(
        (record) =>
          !record.inputResponses ||
          !("content" in record.inputResponses.authorize),
      ) &&
      report.elicitations.some((entry) => entry.mode === "url"),
    url_cancel: () =>
      report.mcp.transport_calls === 2 &&
      report.mcp.executions === 0 &&
      report.elicitations.some((entry) => entry.mode === "url"),
    mrtr_two_rounds: () =>
      report.mcp.transport_calls === 3 &&
      report.mcp.executions === 1 &&
      calls[0].inputResponses == null &&
      calls[0].requestState == null &&
      calls[1].inputResponses?.first?.action === "accept" &&
      calls[1].requestState === "state-first" &&
      calls[2].inputResponses?.first?.action === "accept" &&
      calls[2].inputResponses?.second?.action === "accept" &&
      calls[2].requestState == null &&
      new Set(calls.map((record) => record.id)).size === calls.length &&
      calls.every((record) => record.name === "double_round") &&
      executions[0]?.structured?.requestState == null,
    mrtr_parallel: () => {
      if (report.mcp.transport_calls !== 4 || report.mcp.executions !== 2) {
        return false;
      }
      const retries = calls.filter((record) => record.inputResponses);
      const accepted = retries.find(
        (record) =>
          record.arguments?.action === "a" &&
          record.inputResponses.approval?.action === "accept" &&
          record.inputResponses.approval?.content?.note === "a",
      );
      const cancelled = retries.find(
        (record) =>
          record.arguments?.action === "b" &&
          record.inputResponses.approval?.action === "cancel",
      );
      const results = new Map(
        executions.map((record) => [record.structured?.action, record.structured]),
      );
      return (
        Boolean(accepted) &&
        Boolean(cancelled) &&
        results.get("a")?.result === "accepted" &&
        results.get("a")?.note === "a" &&
        results.get("b")?.result === "cancelled" &&
        report.elicitations.length === 2
      );
    },
    plain_tool: () =>
      report.mcp.transport_calls === 1 &&
      report.mcp.executions === 1 &&
      executions[0]?.structured?.result === "plain-ok" &&
      report.elicitations.length === 0,
    no_interaction_host: () =>
      report.mcp.executions === 1 &&
      executions[0]?.name === "plain_echo" &&
      report.elicitations.length === 0 &&
      calls.some((call) => call.name === "request_approval" && call.inputResponses == null) &&
      !report.acpRequests.some((entry) => entry.method === "elicitation/create"),
    legacy_handshake: () => {
      const initialize = records.filter((record) => record.event === "initialize");
      return (
        report.mcp.transport_calls === 1 &&
        report.mcp.executions === 1 &&
        executions[0]?.structured?.result === "plain-ok" &&
        initialize.length >= 1 &&
        initialize.every((record) => !record.capabilities?.elicitation) &&
        calls.every((record) => record.clientCapabilities == null)
      );
    },
    ask_user_question: () =>
      report.mcp.transport_calls === 0 &&
      report.elicitations.length === 1 &&
      report.elicitations[0].mode === "form" &&
      report.elicitations[0].server === null &&
      report.model.some(
        (record) =>
          record.sawToolResult && String(record.lastContent).includes("Edge"),
      ),
  };
  const check = Object.hasOwn(scenarioChecks, scenario) && scenarioChecks[scenario];
  for (const { kind, error } of report.acpErrors) {
    report.reasons.push(error ?? kind);
  }
  if (!check) {
    report.reasons.push(`unknown scenario: ${scenario}`);
  } else if (!check()) {
    report.reasons.push("scenario assertions failed");
  }
  report.pass = report.reasons.length === 0;
}

try {
  await main();
} catch (error) {
  report.acpErrors.push({ kind: "fatal", error: String(error) });
  report.reasons.push(String(error));
  report.pass = false;
}
process.exitCode = report.pass ? 0 : 1;
process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
