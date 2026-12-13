// Loaded with --import only in the driver's contract tests. Node stands in for the Peri executable.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";
import readline from "node:readline";

if (path.basename(process.argv[1] ?? "") === "acp") {
  const mode = process.env.ACP_DRIVER_TEST_MODE;
  const fixture = JSON.parse(readFileSync(".mcp.json", "utf8")).mcpServers.elicit_fixture;
  const send = (message) => process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", ...message })}\n`);
  const callToolServer = (method, params) => execFileSync(fixture.command, fixture.args, {
    env: { ...process.env, ...fixture.env },
    input: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }) + "\n",
    stdio: ["pipe", "pipe", "inherit"],
  });

  const sessionId = "driver-test";
  const update = (update) => send({ method: "session/update", params: { sessionId, update } });
  const state = (state, stopReason) => update({ sessionUpdate: "state_update", state, stopReason });
  const receipt = (id) => send({ id, result: { messageId: "fixture-message" } });
  for await (const line of readline.createInterface({ input: process.stdin })) {
    const { id, method, params, result, error } = JSON.parse(line);
    if (method === "initialize") {
      if (params.protocolVersion !== 2 || !params.info?.name || !params.info?.version) {
        throw new Error("expected ACP v2 initialize");
      }
      const interactive = !["noninteractive", "unadvertised"].includes(mode);
      if (Boolean(params.capabilities?.elicitation?.form) !== interactive ||
          Boolean(params.capabilities?.elicitation?.url) !== interactive) {
        throw new Error("unexpected elicitation capabilities");
      }
      send({ id, result: {
        protocolVersion: mode === "wrong-version" ? 1 : 2,
        info: { name: "fixture", version: "1" },
      } });
    } else if (method === "session/new") {
      // The lookalike message verifies that a substring in params does not indicate readiness.
      if (mode === "no-list") callToolServer("notifications/test", { label: "tools/list" });
      else if (mode !== "builtin") callToolServer("tools/list", {});
      send({ id, result: { sessionId } });
    } else if (method === "session/prompt") {
      if (params.sessionId !== sessionId) throw new Error("unexpected session");
      if (!["prompt-error", "late-receipt", "bad-receipt"].includes(mode)) receipt(id);
      state("running");
      if (mode !== "builtin") callToolServer("tools/call", { name: "plain_echo", arguments: { action: "deploy" } });
      if (mode === "noninteractive" || mode === "unadvertised") {
        callToolServer("tools/call", { name: "request_approval", arguments: { action: "deploy" } });
      }
      if (mode === "builtin" || mode === "unadvertised") {
        state("requires_action");
        send({ id: "permission", method: "elicitation/create", params: {
          sessionId, mode: "form", message: "Deploy where?",
          requestedSchema: { type: "object", properties: { ask_user_question_0: { type: "string" } } },
        } });
      } else {
        // Exceeds pipe capacity, exercising output delivery on both success and failure.
        update({
          sessionUpdate: "tool_call_update", toolCallId: "fixture",
          content: [{ type: "content", content: { type: "text", text: "x".repeat(256 * 1024) } }],
        });
        if (mode === "malformed") send({ id: "stray", result: {} });
        if (mode === "prompt-error") send({ id, error: { code: -32603, message: "prompt failed after tool" } });
        if (mode === "bad-receipt") send({ id, result: { stopReason: "end_turn" } });
        state("idle", mode === "cancelled" ? "cancelled" : "end_turn");
        if (mode === "late-receipt") receipt(id);
      }
    } else if (method === "session/close") {
      if (params.sessionId !== sessionId) throw new Error("unexpected session");
      send({ id, result: {} });
    } else if (id === "permission") {
      if (mode === "builtin") {
        if (result?.action !== "accept") throw new Error("expected accepted answer");
        const settings = JSON.parse(readFileSync(path.join(process.env.HOME, ".peri/settings.json"), "utf8"));
        const { baseUrl } = settings.config.providers[0];
        const response = await fetch(baseUrl + "/chat/completions", {
          method: "POST", body: JSON.stringify({ messages: [{ role: "tool", content: result.content.ask_user_question_0 }] }),
        });
        await response.text();
      } else if (error?.code !== -32601) {
        throw new Error("expected unsupported elicitation");
      }
      state("idle", "end_turn");
    }
  }
  // Prevent Node from trying to resolve the synthetic "acp" entry point after EOF.
  if (mode === "crash") process.kill(process.pid, "SIGKILL");
  if (mode === "force-cleanup") {
    // Exit 0 on SIGTERM; the driver must still distinguish this from a graceful EOF.
    process.once("SIGTERM", () => process.exit(0));
    setInterval(() => {}, 1000);
    await new Promise(() => {});
  }
  process.exit(0);
}
