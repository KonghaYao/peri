import { expect, open, test } from "nsh/test";
import type { Workspace } from "../../src/domain";
import {
  done,
  endpoint,
  fixture,
  frame,
  lastKey,
  network,
  openWeb,
  pairWeb,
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
    ["POST " + endpoint + "load"]: { body: { sessionId: "s1", status: "idle", messages: [{ role: "user", text: "来自 Peri 的历史" }] } },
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

test("/api/load 失败显示错误与重试，不展示本地旧历史", async () => {
  let tries = 0;
  const old = { ...fixture(), sessions: { s1: { project: "super" } } };
  const a = await openWeb({
    storage: { [workspaceKey]: JSON.stringify(old) },
    network: network({
      ["POST " + endpoint + "list"]: { body: { sessions: [{ sessionId: "s1", title: "Peri 会话" }] } },
      ["POST " + endpoint + "load"]: () => {
        tries++;
        return tries === 1
          ? { status: 503, body: { error: "历史读取失败" } }
          : { body: { sessionId: "s1", status: "idle", messages: [{ role: "assistant", text: "恢复记录" }] } };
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

test("位置提示不作为工作区读取，初次连接导入 Mini 的会话", async () => {
  const a = await openWeb({ storage: { [lastKey]: JSON.stringify({ ...fixture(), profile: "旧位置快照" }) } });
  await a.wait(300);
  const saved = JSON.parse(a.storage()[workspaceKey]);
  expect(saved.profile).not.toBe("旧位置快照");
  expect(saved.sessions["example-1"]).toEqual({ project: "default" });
  await a.press("打开 Peri登录对接问题");
  await a.waitFor("继续任务吧");
  expect(payload(a, "load")).toEqual({ sessionId: "example-2" });
});

test("版本未知的本地记录保留原始内容并走导出路径", async () => {
  const raw = JSON.stringify({ version: 9, secret: "UNKNOWN_SECRET" });
  const a = await open("../../App.tsx", {
    width: 1365,
    height: 1022,
    platform: "web",
    clock: {},
    storage: { [workspaceKey]: raw },
    network: network(),
  });
  await pairWeb(a);
  await a.waitFor("检查本地数据");
  await a.press("检查本地数据");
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
  await a.wait(300);
  const raw = a.storage()[workspaceKey];
  expect(raw).not.toContain("SECRET_");
  const saved = JSON.parse(raw);
  expect(saved.lastProject).toBe(undefined);
  expect(Object.keys(saved).sort()).toEqual([
    "drafts",
    "profile",
    "project",
    "projects",
    "sessions",
    "sources",
    "version",
  ]);
  expect(Object.keys(saved.projects[0]).sort()).toEqual(["id", "instructions", "title"]);
  expect(Object.keys(saved.sources[0]).sort()).toEqual(["body", "id", "kind", "project", "title"]);
  expect(Object.keys(saved.drafts["p:super"]).sort()).toEqual(["sources", "text"]);
  expect(saved.sessions["session-a"]).toEqual({ project: "super", archived: false });
});
