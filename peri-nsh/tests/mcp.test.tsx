import { expect, test } from "nsh/test";
import type { Workspace } from "../domain";
import { endpoint, fixture, network, openWeb, payload, sent, storageOf } from "./helpers";

const server = {
  name: "github",
  transport: "http",
  connectionStatus: "connected",
  oauthStatus: "authorized",
  toolsCount: 2,
  tools: [
    { name: "search", description: "搜索仓库" },
    { name: "read", description: null },
  ],
  resourcesCount: 1,
  resources: [{ uri: "repo://readme", name: "README", description: "项目说明" }],
  subscriptions: {
    resources: ["repo://readme"],
    toolsListChanged: true,
    promptsListChanged: false,
    resourcesListChanged: true,
  },
  version: "1.2.3",
  connectedAt: "2026-12-12T00:00:00Z",
  protocolVersion: "2026-07-28",
  errorSummary: "上次连接失败",
  url: "https://user:pass@example.test/mcp?token=secret",
  registry: { registry: "https://registry.example", name: "github", version: "1.2.3" },
  control: { restart: true, stop: false, unavailableReason: "session_policy" },
  source: "plugin-source-marker",
};

function withSession(): Workspace {
  const w = fixture();
  w.sessions["session-a"] = { project: "super" };
  return w;
}

function mcp() {
  return network({
    ["POST " + endpoint + "list"]: { body: { sessions: [{ sessionId: "session-a", title: "MCP 会话" }] } },
    ["POST " + endpoint + "mcp"]: { body: { servers: [server] } },
  });
}

test("MCP 服务器列表完整展示宿主字段且只读", async () => {
  const w = withSession();
  const a = await openWeb({ storage: storageOf(w), network: mcp() });
  await a.press("MCP 会话 >> nth=0");
  await a.press("MCP 服务器");
  await a.waitFor("服务器 1");
  expect(payload(a, "mcp")).toEqual({ sessionId: "session-a" });
  const text = a.texts().join(" ");
  for (const name of [
    "name",
    "transport",
    "connectionStatus",
    "oauthStatus",
    "toolsCount",
    "tools",
    "resourcesCount",
    "resources",
    "subscriptions",
    "version",
    "connectedAt",
    "protocolVersion",
    "errorSummary",
    "url",
    "registry",
    "control",
  ])
    expect(text).toContain(name);
  for (const value of [
    "github",
    "http",
    "connected",
    "authorized",
    "搜索仓库",
    "repo://readme",
    "2026-12-12T00:00:00Z",
    "2026-07-28",
    "上次连接失败",
    "https://user:pass@example.test/mcp?token=secret",
    "https://registry.example",
    '"restart":true',
    '"stop":false',
    "session_policy",
  ])
    expect(text).toContain(value);
  expect(text).toContain("只读");
  expect(text).not.toContain("plugin-source-marker");
  expect(sent(a, "plugins")).toHaveLength(0);
  expect(sent(a, "installations")).toHaveLength(0);
});

test("MCP 空列表显示明确空状态", async () => {
  const w = withSession();
  const a = await openWeb({
    storage: storageOf(w),
    network: network({
      ["POST " + endpoint + "list"]: { body: { sessions: [{ sessionId: "session-a", title: "MCP 会话" }] } },
      ["POST " + endpoint + "mcp"]: { body: { servers: [] } },
    }),
  });
  await a.press("MCP 会话 >> nth=0");
  await a.press("MCP 服务器");
  await a.waitFor("没有 MCP 服务器");
  expect(a.texts().join(" ")).toContain("Peri 当前会话没有返回 MCP 服务器");
  await a.press("重新加载");
  expect(sent(a, "mcp")).toHaveLength(2);
});

test("MCP 无会话时显示明确错误并可重试", async () => {
  let calls = 0;
  const a = await openWeb({
    network: network({
      ["POST " + endpoint + "mcp"]: () => {
        calls++;
        return calls === 1
          ? { status: 409, body: { error: "请先准备会话，再查询 MCP 服务器", code: "PERI_SESSION" } }
          : { body: { servers: [server] } };
      },
    }),
  });
  await a.press("MCP 服务器");
  await a.waitFor("重试");
  const text = a.texts().join(" ");
  expect(text).toContain("请先准备会话，再查询 MCP 服务器");
  expect(text).toContain("请先在这个项目发送一条消息");
  expect(text).not.toContain("没有 MCP 服务器");
  expect(JSON.parse(sent(a, "mcp")[0].body ?? "null")).toEqual({});
  await a.press("重试");
  await a.waitFor("服务器 1");
  expect(calls).toBe(2);
  expect(a.texts().join(" ")).not.toContain("请先准备会话");
});

test("窄屏仍能打开 MCP 服务器列表并读到字段", async () => {
  const w = withSession();
  const a = await openWeb({ width: 390, height: 844, storage: storageOf(w), network: mcp() });
  await a.press("打开侧栏");
  await a.press("MCP 服务器");
  await a.waitFor("服务器 1");
  const text = a.texts().join(" ");
  expect(text).toContain("control");
  expect(text).toContain("https://user:pass@example.test/mcp?token=secret");
});

test("旧插件入口已移除，MCP 页面不显示来源归属", async () => {
  const a = await openWeb({
    network: network({
      ["POST " + endpoint + "mcp"]: {
        status: 409,
        body: { error: "请先准备会话，再查询 MCP 服务器", code: "PERI_SESSION" },
      },
    }),
  });
  expect(a.shows("插件")).toBe(false);
  expect(a.shows("MCP 服务器")).toBe(true);
  await a.press("MCP 服务器");
  await a.waitFor("重试");
  expect(sent(a, "plugins")).toHaveLength(0);
});
