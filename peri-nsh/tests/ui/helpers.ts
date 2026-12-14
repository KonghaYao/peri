import { open, type App, type OpenOptions, type StubRequest, type StubResponse } from "nsh/test";
import { emptyDraft, type Source, type Message, type SessionInfo, type Workspace } from "../../src/domain";

export const cwd = "/tmp/peri-nsh-test";
export const endpoint = "http://127.0.0.1:49168/api/";
export const testCode = "temporary-test-token";
export const webHeaders = { "X-Peri-Web-Session": "s".repeat(43) };
export const workspaceKey = "peri.nsh.mini:" + cwd;
export const lastKey = "peri.nsh.mini.port";
export const info = { version: "1", cwd, desktop: true, backend: "mini", miniMode: "managed", instanceId: "test-instance-a" };
export const choices = { model: "alpha" };
const frame = (value: object) => JSON.stringify(value) + "\n";
export { frame };
const started = frame({ type: "session", sessionId: "session-a" });
export { started };
export const done = (text: string) =>
  frame({ type: "done", sessionId: "session-a", stopReason: "end_turn", text });
export const answer = { body: started + frame({ type: "delta", text: "第一" }) + done("第一段内容") };

const cases = [
  ["Peri无头OAuth回调计划网", "规划登录流程", "请确认回调地址。", "super"],
  ["Peri登录对接问题", "继续任务吧", "先检查本地回调。", "super"],
  ["形式化数学贡献 plan", "如何安排验证？", "可以单独验证每个引理。", "math"],
  ["连接 Sandbox方式", "检查部署情况", "服务已启动。", "super"],
  ["架构审查报告", "请检查模块依赖", "依赖检查完毕。", "super"],
  ["测试修复计划", "继续修复 H01，检查结束后的终端状态。", "先复现失败。", "super"],
];
const sampleThreads = cases.map(([title, user, reply, project], i) => ({
  id: "example-" + (i + 1),
  title,
  project,
  updated: new Date(2026, 11, [9, 9, 8, 8, 8, 8][i], 14 - i).getTime(),
  messages: [
    { role: "user", text: user },
    { role: "assistant", text: reply },
  ] as Message[],
}));
const sample = {
  projects: [
    { id: "math", title: "Math Agent", instructions: "" },
    { id: "super", title: "SuperAgent", instructions: "" },
  ],
  sources: [
    { id: "peri", project: "super", kind: "link", title: "Peri · GitHub", body: "https://github.com/KonghaYao/peri" },
    { id: "nsh", project: "super", kind: "link", title: "Native Shell", body: "https://nsh.dev/" },
  ] as Source[],
};
export const sampleSessions: SessionInfo[] = sampleThreads.map((t) => ({
  sessionId: t.id,
  title: t.title,
  updatedAt: new Date(t.updated).toISOString(),
}));
const sampleHistory = new Map<string, Message[]>(sampleThreads.map((t) => [t.id, t.messages]));
export function historyFor(id: string): Message[] {
  return sampleHistory.get(id) ?? [];
}

export type Fixtures = Record<string, StubResponse | ((r: StubRequest) => StubResponse)>;

export function fixture(): Workspace {
  return {
    version: 2,
    projects: sample.projects.map((p) => ({ ...p })),
    sources: sample.sources.map((s) => ({ ...s })),
    drafts: { "p:super": { ...emptyDraft() } },
    project: "super",
    profile: "Ki",
    sessions: Object.fromEntries(sampleThreads.map((t) => [t.id, { project: t.project }])),
  };
}

export function storageOf(w: Workspace = fixture()): Record<string, string> {
  return { [workspaceKey]: JSON.stringify(w) };
}

export function network(extra: Fixtures = {}): Fixtures {
  const key = "POST " + endpoint;
  return {
    [key + "info"]: { body: info, headers: webHeaders },
    [key + "list"]: { body: { sessions: sampleSessions } },
    [key + "load"]: (r: StubRequest) => {
      let id = "";
      try {
        id = JSON.parse(r.body ?? "{}").sessionId ?? "";
      } catch {
        id = "";
      }
      return { body: { sessionId: id, status: "idle", messages: historyFor(id) } };
    },
    [key + "contains"]: (r) => ({
      body: { sessionId: JSON.parse(r.body ?? "{}").sessionId, matched: false },
    }),
    [key + "prepare"]: (r) => {
      const body = JSON.parse(r.body ?? "{}");
      return { body: { model: body.model || "alpha", sessionId: body.sessionId || "session-a" } };
    },
    [key + "answer"]: { body: { ok: true } },
    [key + "tools"]: { body: { tools: [] } },
    [key + "send"]: answer,
    [key + "permission"]: { body: { ok: true } },
    [key + "cancel"]: { body: { ok: true } },
    ...extra,
  };
}

export async function pairWeb(a: App) {
  await a.type("本次配对码", testCode);
  await a.press("连接 Peri");
}

export async function openWeb(options: OpenOptions = {}) {
  const a = await open("../../App.tsx", {
    width: 1365,
    height: 1022,
    platform: "web",
    clock: {},
    storage: storageOf(),
    network: network(),
    ...options,
  });
  await pairWeb(a);
  await a.waitFor("消息", { timeout: 1500 });
  return a;
}

export async function openDesktop(options: OpenOptions = {}) {
  const a = await open("../../App.tsx", {
    width: 1365,
    height: 1022,
    platform: "linux",
    clock: {},
    storage: storageOf(),
    network: network(),
    ...options,
  });
  await a.press("连接 Peri");
  await a.type("桌面配对码", testCode);
  await a.press("连接本机 Peri");
  await a.waitFor("消息", { timeout: 1500 });
  return a;
}

export const sent = (a: App, route: string) => a.requests().filter((r) => r.url === endpoint + route);
export const payload = (a: App, route: string) => JSON.parse(sent(a, route).at(-1)?.body ?? "null");
