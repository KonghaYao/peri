import { open, type App, type OpenOptions, type StubRequest, type StubResponse } from "nsh/test";
import { emptyDraft, previewWorkspace, type Message, type SessionInfo, type Workspace } from "../domain";

export const cwd = "/tmp/peri-nsh-test";
export const endpoint = "http://127.0.0.1:49168/api/";
export const testCode = "temporary-test-token";
export const workspaceKey = "peri.nsh.acp.v1:" + cwd;
export const lastKey = "peri.nsh.last.v1";
export const demoKey = "peri.nsh.demo.v1";
export const info = { version: "1", cwd, desktop: true, instanceId: "test-instance-a" };
export const choices = {
  model: "alpha",
  effort: "low",
  models: [
    { id: "alpha", name: "Alpha" },
    { id: "beta", name: "Beta" },
  ],
  efforts: [
    { id: "low", name: "Low" },
    { id: "high", name: "High" },
  ],
};

const frame = (value: object) => JSON.stringify(value) + "\n";
export { frame };
const started = frame({ type: "session", sessionId: "session-a" });
export { started };
export const done = (text: string) =>
  frame({ type: "done", sessionId: "session-a", stopReason: "end_turn", text });
export const answer = { body: started + frame({ type: "delta", text: "第一" }) + done("第一段内容") };

// The sample sessions mirror the old local fixture so existing UI flows keep
// their titles. Messages reach the client through `/api/load`, never storage.
const sample = previewWorkspace();
const sampleThreads = sample.threads.filter((t) => !!t.project);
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
    [key + "info"]: { body: info },
    [key + "list"]: { body: { sessions: sampleSessions } },
    [key + "load"]: (r: StubRequest) => {
      let id = "";
      try {
        id = JSON.parse(r.body ?? "{}").sessionId ?? "";
      } catch {
        id = "";
      }
      return { body: { messages: historyFor(id) } };
    },
    [key + "prepare"]: { body: { ...choices, sessionId: "session-a" } },
    [key + "send"]: answer,
    [key + "permission"]: { body: { ok: true } },
    [key + "cancel"]: { body: { ok: true } },
    ...extra,
  };
}

export async function openWeb(options: OpenOptions = {}) {
  const a = await open("../App.tsx", {
    width: 1365,
    height: 1022,
    platform: "web",
    clock: {},
    storage: storageOf(),
    network: network(),
    ...options,
  });
  await a.waitFor("消息", { timeout: 1500 });
  return a;
}

export async function openDesktop(options: OpenOptions = {}) {
  const a = await open("../App.tsx", {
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
