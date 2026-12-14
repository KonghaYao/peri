import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { text } from "node:stream/consumers";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const driver = fileURLToPath(new URL("./run_0728_acp_e2e.mjs", import.meta.url));
const peer = new URL("./acp_driver_test_peer.mjs", import.meta.url);
const repo = fileURLToPath(new URL("../../../", import.meta.url));

async function run(t, mode, scenario = "plain_tool") {
  const dir = await mkdtemp(path.join(tmpdir(), "acp-driver-test-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const child = spawn(process.execPath, [driver, scenario], {
    cwd: repo,
    env: {
      ...process.env, TMP: dir, TEMP: dir, TMPDIR: dir,
      PERI_REPO_ROOT: repo, PERI_BIN: process.execPath, ACP_DRIVER_TEST_MODE: mode,
      NODE_OPTIONS: `--import=${peer.href}`,
    },
    timeout: 35_000,
    stdio: ["ignore", "pipe", "pipe"],
  });
  const exited = new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("close", (code, signal) => signal ? reject(new Error(`driver stopped by ${signal}`)) : resolve(code));
  });
  const [code, stdout, stderr] = await Promise.all([exited, text(child.stdout), text(child.stderr)]);
  assert.equal(stderr, "");
  return { code, report: JSON.parse(stdout) };
}

for (const [mode, expectedCode] of [["success", 0], ["late-receipt", 0], ["prompt-error", 1]]) {
  test(`driver reports the full tool result and prompt outcome (${mode})`, async (t) => {
    const { code, report } = await run(t, mode);
    assert.equal(code, expectedCode);
    assert.equal(report.pass, expectedCode === 0);
    assert.equal(report.mcp.executions, 1);
    const tool = report.timeline.find((event) => event.event === "tool_call_update");
    assert.equal(tool.content[0].content.text.length, 256 * 1024);
    if (mode === "prompt-error") assert.match(report.reasons.join(" "), /prompt failed after tool/);
    else assert.deepEqual(report.prompt, { messageId: "fixture-message", stopReason: "end_turn" });
  });
}

test("the driver requires ACP v2, an insertion receipt and an idle end_turn", async (t) => {
  const cases = [
    ["wrong-version", /did not negotiate ACP v2/],
    ["bad-receipt", /no messageId/],
    ["cancelled", /unexpected idle stop reason: cancelled/],
  ];
  await Promise.all(cases.map(async ([mode, reason]) => {
    const { code, report } = await run(t, mode);
    assert.equal(code, 1);
    assert.match(report.reasons.join(" "), reason);
  }));
});

test("a missing tools/list response prevents dispatch of session/prompt", async (t) => {
  const { code, report } = await run(t, "no-list");
  assert.equal(code, 1);
  assert.equal(report.pass, false);
  assert.match(report.reasons.join(" "), /timeout waiting for fixture tools\/list/);
  assert.equal(report.mcp.transport_calls, 0);
  assert.equal(report.prompt, null);
});

test("the non-interactive peer receives no unadvertised elicitation", async (t) => {
  const { code, report } = await run(t, "noninteractive", "no_interaction_host");
  assert.equal(code, 0);
  assert.equal(report.pass, true);
  assert.deepEqual(report.acpErrors, []);
  const invalid = await run(t, "unadvertised", "no_interaction_host");
  assert.equal(invalid.code, 1);
  assert.match(invalid.report.reasons.join(" "), /non_interactive_client/);
});

test("real MCP evidence cannot hide abnormal ACP exit or a stray response", async (t) => {
  const cases = [
    ["crash", /ACP shutdown failed/],
    ["force-cleanup", /forced SIGTERM/],
    ["malformed", /unexpected_response/],
  ];
  await Promise.all(cases.map(async ([mode, reason]) => {
    const { code, report } = await run(t, mode);
    assert.equal(code, 1);
    assert.equal(report.mcp.executions, 1);
    assert.match(report.reasons.join(" "), reason);
  }));
});

test("the built-in AskUserQuestion scenario can finish without external MCP discovery", async (t) => {
  const { code, report } = await run(t, "builtin", "ask_user_question");
  assert.equal(code, 0);
  assert.equal(report.pass, true);
  assert.equal(report.mcp.transport_calls, 0);
  assert.equal(report.elicitations.length, 1);
});
