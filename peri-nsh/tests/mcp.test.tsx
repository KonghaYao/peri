import { expect, test } from "nsh/test";
import type { Workspace } from "../domain";
import { endpoint, fixture, network, openWeb, payload, sent, storageOf } from "./helpers";

const server = {
  name: "github",
  transport: "http",
  connectionStatus: "connected",
  oauthStatus: "authorized",
  activeFlowId: "flow-1",
  toolsCount: 2,
  tools: [
    {
      name: "search",
      description: "搜索仓库",
      inputSchema: {
        type: "object",
        properties: {
          query: { type: "string", description: "搜索关键词" },
          limit: { type: "integer", description: "返回数量" },
        },
        required: ["query"],
      },
    },
    { name: "read", description: null },
  ],
  resourcesCount: 1,
  resources: [{ uri: "repo://readme", name: "README", description: "项目说明", mimeType: "text/markdown" }],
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
  extension: { label: "扩展字段", nested: { level: 2 }, tags: ["alpha", "beta"] },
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

test("MCP 服务器列表结构化展示宿主字段且只读", async () => {
  const w = withSession();
  const a = await openWeb({ storage: storageOf(w), network: mcp() });
  await a.press("MCP 会话 >> nth=0");
  await a.press("MCP 服务器");
  await a.waitFor("github");
  expect(payload(a, "mcp")).toEqual({ sessionId: "session-a" });
  const text = a.texts().join(" ");
  for (const name of [
    "版本",
    "协议版本",
    "连接时间",
    "URL",
    "上次错误",
    "工具 · 2",
    "资源 · 1",
    "订阅",
    "服务器控制（只读）",
    "Registry",
  ])
    expect(text).toContain(name);
  for (const value of [
    "已连接",
    "已授权",
    "http",
    "1.2.3",
    "2026-07-28",
    "2026-12-12T00:00:00Z",
    "上次连接失败",
    "https://user:pass@example.test/mcp?token=secret",
    "search",
    "搜索仓库",
    "参数 · 2",
    "query",
    "string",
    "必填",
    "limit",
    "integer",
    "可选",
    "搜索关键词",
    "返回数量",
    "repo://readme",
    "README",
    "text/markdown",
    "资源更新",
    "已订阅",
    "未订阅",
    "重启",
    "可用",
    "停止",
    "不可用",
    "当前会话策略禁止（session_policy）",
    "github",
    "https://registry.example",
  ])
    expect(text).toContain(value);
  expect(text).toContain("只读");
  expect(text).not.toContain("plugin-source-marker");
  for (const raw of ['{"', '"restart":', '"tools":[', '"properties":', '"resources":'])
    expect(text).not.toContain(raw);
  await a.press("更多信息");
  await a.waitFor("flow-1");
  const detail = a.texts().join(" ");
  expect(detail).toContain("flow-1");
  expect(detail).toContain("扩展字段");
  expect(detail).toContain("level");
  expect(detail).toContain("alpha");
  expect(detail).toContain("beta");
  expect(detail).not.toContain('{"');
  expect(sent(a, "plugins")).toHaveLength(0);
  expect(sent(a, "installations")).toHaveLength(0);
});

test("MCP 服务器缺失可选数据时显示明确空状态", async () => {
  const w = withSession();
  const a = await openWeb({
    storage: storageOf(w),
    network: network({
      ["POST " + endpoint + "list"]: { body: { sessions: [{ sessionId: "session-a", title: "MCP 会话" }] } },
      ["POST " + endpoint + "mcp"]: {
        body: {
          servers: [
            {
              name: "local",
              transport: "stdio",
              connectionStatus: "disconnected",
              oauthStatus: "none",
              toolsCount: 0,
              resourcesCount: 0,
            },
          ],
        },
      },
    }),
  });
  await a.press("MCP 会话 >> nth=0");
  await a.press("MCP 服务器");
  await a.waitFor("local");
  const text = a.texts().join(" ");
  for (const value of [
    "已断开",
    "无需授权",
    "stdio",
    "尚未连接",
    "未协商",
    "未声明工具",
    "未声明资源",
    "未配置订阅",
    "宿主未提供控制信息",
    "未通过 Registry 安装",
  ])
    expect(text).toContain(value);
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
  await a.waitFor("github");
  expect(calls).toBe(2);
  expect(a.texts().join(" ")).not.toContain("请先准备会话");
});

test("窄屏仍能打开 MCP 服务器列表并读到结构化字段", async () => {
  const w = withSession();
  const a = await openWeb({ width: 390, height: 844, storage: storageOf(w), network: mcp() });
  await a.press("打开侧栏");
  await a.press("MCP 服务器");
  await a.waitFor("github");
  const text = a.texts().join(" ");
  expect(text).toContain("工具 · 2");
  expect(text).toContain("参数 · 2");
  expect(text).toContain("服务器控制（只读）");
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
