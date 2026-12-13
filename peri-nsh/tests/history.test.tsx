import { expect, open, test } from "nsh/test";
import type { Workspace } from "../domain";
import {
  demoKey,
  done,
  endpoint,
  fixture,
  frame,
  lastKey,
  network,
  openWeb,
  payload,
  sent,
  started,
  storageOf,
  workspaceKey,
} from "./helpers";

const tool = (value: object) => frame({ type: "tool", ...value });

test("完成一轮后本地快照不含消息与工具", async () => {
  const a = await openWeb({
    network: network({
      ["POST " + endpoint + "send"]: {
        body:
          started +
          tool({
            phase: "start",
            id: "t1",
            name: "Bash",
            kind: "execute",
            status: "in_progress",
            rawInput: { command: "echo secret" },
          }) +
          tool({
            phase: "end",
            id: "t1",
            name: "Bash",
            kind: "execute",
            status: "completed",
            rawInput: { command: "echo secret" },
            output: "TOOL_OUTPUT_SECRET",
            isError: false,
          }) +
          frame({ type: "delta", text: "第一" }) +
          done("第一段内容"),
      },
    }),
  });
  await a.type("消息", "本地不留存消息");
  await a.press("发送");
  await a.waitFor("复制回复");
  await a.wait(300);
  const raw = a.storage()[workspaceKey];
  expect(raw).not.toContain("本地不留存消息");
  expect(raw).not.toContain("第一段内容");
  expect(raw).not.toContain("TOOL_OUTPUT_SECRET");
  const saved: Workspace = JSON.parse(raw);
  expect(saved.version).toBe(2);
  expect((saved as unknown as { threads?: unknown }).threads).toBe(undefined);
  expect(saved.sessions["session-a"]).toMatchObject({ project: "super" });
});

test("刷新后从 Peri 拉取历史，本地不保存消息", async () => {
  const w = fixture();
  w.sessions["s1"] = { project: "super" };
  const files = storageOf(w);
  const remote = network({
    ["POST " + endpoint + "list"]: { body: { sessions: [{ sessionId: "s1", title: "Peri 会话" }] } },
    ["POST " + endpoint + "load"]: { body: { messages: [{ role: "user", text: "来自 Peri 的历史" }] } },
  });
  const a = await openWeb({ storage: files, network: remote });
  expect(JSON.stringify(a.storage())).not.toContain("来自 Peri 的历史");
  await a.press("Peri 会话 >> nth=0");
  await a.waitFor("来自 Peri 的历史");
  expect(payload(a, "load")).toEqual({ sessionId: "s1" });
  expect(a.storage()[workspaceKey]).not.toContain("来自 Peri 的历史");
  const b = await openWeb({ storage: a.storage(), network: remote });
  await b.press("Peri 会话 >> nth=0");
  await b.waitFor("来自 Peri 的历史");
  expect(payload(b, "load")).toEqual({ sessionId: "s1" });
});

test("旧 v1 快照迁移保留非历史数据并丢弃消息与工具", async () => {
  const old = {
    version: 1,
    project: "super",
    profile: "Ki",
    projects: [{ id: "super", title: "SuperAgent", instructions: "项目规则" }],
    sources: [{ id: "s1", project: "super", kind: "note", title: "资料", body: "资料正文" }],
    drafts: {
      "p:super": { text: "保留项目草稿", sources: [], plugins: [] },
      "t:old-thread": { text: "保留会话草稿", sources: [], plugins: [] },
    },
    threads: [
      {
        id: "old-thread",
        project: "super",
        title: "旧标题",
        updated: 1,
        sessionId: "sess-old",
        messages: [
          { role: "user", text: "旧消息" },
          {
            role: "assistant",
            text: "旧回答",
            tools: [{ id: "t", name: "Bash", status: "completed", output: "旧工具输出" }],
          },
        ],
      },
    ],
  };
  const a = await openWeb({
    storage: { [workspaceKey]: JSON.stringify(old) },
    network: network({
      ["POST " + endpoint + "list"]: {
        body: { sessions: [{ sessionId: "sess-old", title: "Peri 标题" }] },
      },
      ["POST " + endpoint + "load"]: { body: { messages: [] } },
    }),
  });
  const raw = a.storage()[workspaceKey];
  expect(raw).not.toContain("旧消息");
  expect(raw).not.toContain("旧回答");
  expect(raw).not.toContain("旧工具输出");
  expect(raw).not.toContain("旧标题");
  const saved: Workspace = JSON.parse(raw);
  expect(saved.version).toBe(2);
  expect(saved.projects[0]).toMatchObject({ id: "super", title: "SuperAgent", instructions: "项目规则" });
  expect(saved.sources[0]).toMatchObject({ id: "s1", title: "资料" });
  expect(saved.profile).toBe("Ki");
  expect(saved.drafts["p:super"].text).toBe("保留项目草稿");
  expect(saved.drafts["t:sess-old"].text).toBe("保留会话草稿");
  expect(saved.sessions["sess-old"]).toEqual({ project: "super" });
  expect((saved as unknown as { threads?: unknown }).threads).toBe(undefined);
  expect(a.shows("Peri 标题")).toBe(true);
  expect(a.shows("旧消息")).toBe(false);
  await a.press("Peri 标题 >> nth=0");
  expect(a.shows("旧消息")).toBe(false);
});

test("/api/load 失败显示错误与重试，不展示本地旧历史", async () => {
  let tries = 0;
  const old = {
    version: 1,
    project: "super",
    profile: "Ki",
    projects: [{ id: "super", title: "SuperAgent", instructions: "" }],
    sources: [],
    drafts: {},
    threads: [
      {
        id: "old",
        project: "super",
        title: "旧标题",
        updated: 1,
        sessionId: "s1",
        messages: [{ role: "user", text: "旧本地消息" }],
      },
    ],
  };
  const a = await openWeb({
    storage: { [workspaceKey]: JSON.stringify(old) },
    network: network({
      ["POST " + endpoint + "list"]: { body: { sessions: [{ sessionId: "s1", title: "Peri 会话" }] } },
      ["POST " + endpoint + "load"]: () => {
        tries++;
        return tries === 1
          ? { status: 503, body: { error: "历史读取失败" } }
          : { body: { messages: [{ role: "assistant", text: "恢复记录" }] } };
      },
    }),
  });
  await a.press("Peri 会话 >> nth=0");
  await a.waitFor("历史读取失败");
  expect(a.shows("重试读取历史")).toBe(true);
  expect(a.shows("旧本地消息")).toBe(false);
  expect(a.storage()[workspaceKey]).not.toContain("旧本地消息");
  await a.press("重试读取历史");
  await a.waitFor("恢复记录");
  expect(sent(a, "load")).toHaveLength(2);
});

const legacy = (project = "super", title = "旧项目") =>
  JSON.stringify({
    version: 1,
    project,
    profile: "Ki",
    projects: [{ id: project, title, instructions: "" }],
    sources: [],
    drafts: {},
    threads: [
      {
        id: "old-thread",
        project,
        title: "OLD_THREAD_TITLE",
        updated: 1,
        sessionId: "sess-old",
        messages: [{ role: "user", text: "OLD_THREAD_SECRET" }],
        tools: [{ id: "t1", name: "Bash", status: "completed", output: "OLD_TOOL_SECRET" }],
      },
    ],
  });

test("工作区加载后删除旧演示快照，只删该键", async () => {
  const files = storageOf();
  files[demoKey] = legacy("super", "SuperAgent");
  const a = await openWeb({ storage: files });
  expect(a.storage()[demoKey]).toBe(undefined);
  expect(a.storage()[workspaceKey]).toBe(files[workspaceKey]);
  expect(JSON.stringify(a.storage())).not.toContain("OLD_THREAD_SECRET");
});

test("仅位置键含旧快照时迁移到工作区并清除历史", async () => {
  const a = await openWeb({ storage: { [lastKey]: legacy("super", "位置快照项目") } });
  const raw = a.storage()[workspaceKey];
  expect(raw).toBeTruthy();
  expect(raw).not.toContain("OLD_THREAD_SECRET");
  expect(raw).not.toContain("OLD_TOOL_SECRET");
  expect(raw).not.toContain("OLD_THREAD_TITLE");
  const saved = JSON.parse(raw);
  expect(saved.version).toBe(2);
  expect(saved.sessions["sess-old"]).toEqual({ project: "super" });
  expect(a.storage()[lastKey]).toBe("");
  expect(a.shows("位置快照项目")).toBe(true);
  expect(JSON.stringify(a.storage())).not.toContain("OLD_THREAD_SECRET");
});

test("工作区已有数据时不采用位置键快照，但清除其中的历史", async () => {
  const base = JSON.stringify(fixture());
  const a = await openWeb({
    storage: { [workspaceKey]: base, [lastKey]: legacy("math", "位置快照项目") },
  });
  expect(a.storage()[workspaceKey]).toBe(base);
  expect(a.storage()[lastKey]).toBe("");
  expect(JSON.stringify(a.storage())).not.toContain("OLD_THREAD_SECRET");
  expect(a.shows("SuperAgent")).toBe(true);
  expect(a.shows("位置快照项目")).toBe(false);
});

test("v1 lastProject 类型非法时修复为 null 且可再次读取", async () => {
  const old = JSON.parse(legacy());
  old.lastProject = 123;
  const files = { [workspaceKey]: JSON.stringify(old) };
  const a = await openWeb({ storage: files });
  const raw = a.storage()[workspaceKey];
  const saved = JSON.parse(raw);
  expect(saved.version).toBe(2);
  expect(saved.lastProject).toBe(null);
  expect(raw).not.toContain("OLD_THREAD_SECRET");
  const b = await openWeb({ storage: a.storage() });
  expect(b.storage()[workspaceKey]).toBe(raw);
  expect(b.shows("导出未读取的记录")).toBe(false);
});

test("版本未知的本地记录保留原始内容并走导出路径", async () => {
  const raw = JSON.stringify({ version: 9, secret: "UNKNOWN_SECRET" });
  const a = await open("../App.tsx", {
    width: 1365,
    height: 1022,
    platform: "web",
    clock: {},
    storage: { [workspaceKey]: raw },
    network: network(),
  });
  await a.waitFor("导出未读取的记录");
  expect(a.storage()[workspaceKey]).toBe(raw);
  await a.press("导出未读取的记录");
  expect(a.shows("导出未读取的记录")).toBe(true);
});

test("v2 快照只保留白名单字段，丢弃标题与消息历史", async () => {
  const w = fixture() as unknown as Record<string, unknown>;
  w.extra = "SECRET_ROOT";
  w.lastProject = 123;
  (w.projects as Record<string, unknown>[])[0].extra = "SECRET_PROJECT";
  (w.sources as Record<string, unknown>[])[0].extra = "SECRET_SOURCE";
  (w.drafts as Record<string, Record<string, unknown>>)["p:super"].extra = "SECRET_DRAFT";
  (w.sessions as Record<string, Record<string, unknown>>)["session-a"] = {
    project: "super",
    archived: false,
    title: "SECRET_TITLE",
    messages: [{ role: "user", text: "SECRET_SESSION" }],
    tools: [{ output: "SECRET_TOOL" }],
  };
  const a = await openWeb({ storage: { [workspaceKey]: JSON.stringify(w) } });
  const raw = a.storage()[workspaceKey];
  expect(raw).not.toContain("SECRET_");
  const saved = JSON.parse(raw);
  expect(saved.lastProject).toBe(null);
  expect(Object.keys(saved).sort()).toEqual([
    "drafts",
    "lastProject",
    "profile",
    "project",
    "projects",
    "sessions",
    "sources",
    "version",
  ]);
  expect(Object.keys(saved.projects[0]).sort()).toEqual(["id", "instructions", "title"]);
  expect(Object.keys(saved.sources[0]).sort()).toEqual(["body", "id", "kind", "project", "title"]);
  expect(Object.keys(saved.drafts["p:super"]).sort()).toEqual(["plugins", "sources", "text"]);
  expect(saved.sessions["session-a"]).toEqual({ project: "super", archived: false });
});
