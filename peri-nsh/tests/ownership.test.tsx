import { expect, test } from "nsh/test";
import { endpoint, fixture, network, openWeb, payload, sent, storageOf } from "./helpers";

const sessions = [
  { sessionId: "kept", title: "保留会话", updatedAt: "2026-06-01T10:00:00" },
  { sessionId: "orphan", title: "孤立会话", updatedAt: "2026-06-02T10:00:00" },
  { sessionId: "lost", title: "失主会话", updatedAt: "2026-06-03T10:00:00" },
  { sessionId: "lost-archived", title: "失主归档", updatedAt: "2026-06-04T10:00:00" },
];
const hidden = ["孤立会话", "失主会话", "失主归档"];

function workspace() {
  const w = fixture();
  w.sessions = {
    kept: { project: "super" },
    lost: { project: "missing" },
    "lost-archived": { project: "missing", archived: true },
  };
  return w;
}

function servers() {
  return network({
    ["POST " + endpoint + "list"]: { body: { sessions } },
    ["POST " + endpoint + "load"]: { body: { sessionId: "kept", status: "idle", messages: [{ role: "user", text: "保留历史" }] } },
  });
}

test("未归属和失效归属的 Peri 会话不出现在列表与选择器", async () => {
  const a = await openWeb({ storage: storageOf(workspace()), network: servers() });
  expect(a.shows("保留会话")).toBe(true);
  for (const title of hidden) expect(a.shows(title)).toBe(false);
  expect(a.shows("未归属")).toBe(false);

  await a.press("保留会话 >> nth=0");
  await a.waitFor("保留历史");
  expect(payload(a, "load")).toEqual({ sessionId: "kept" });
  await a.press("返回项目");
  expect(a.shows("打开 保留会话")).toBe(true);
  for (const title of hidden) expect(a.shows(title)).toBe(false);

  await a.press("搜索聊天");
  await a.type("搜索内容", "孤立");
  expect(a.shows("没有找到匹配项")).toBe(true);
  expect(a.shows("孤立会话")).toBe(false);
  await a.keyboard.press("escape");

  await a.press("更多");
  await a.press("已归档");
  expect(a.shows("暂无已归档的聊天")).toBe(true);
  expect(a.shows("失主归档")).toBe(false);
  await a.keyboard.press("escape");

  await a.press("更多");
  await a.press("Peri 会话");
  expect(a.shows("保留会话")).toBe(true);
  for (const title of hidden) expect(a.shows(title)).toBe(false);
  expect(a.shows("未归属")).toBe(false);
});

test("dot 不依赖会话列表或项目归属也能打开", async () => {
  const a = await openWeb({
    network: network({
      ["POST " + endpoint + "list"]: { body: { sessions: [] } },
      ["POST " + endpoint + "dot"]: { body: { sessionId: "dot-independent" } },
      ["POST " + endpoint + "load"]: { body: { sessionId: "dot-independent", status: "idle", messages: [{ role: "user", text: "dot 独立历史" }] } },
    }),
  });
  await a.press("dot");
  await a.waitFor("dot 独立历史");
  expect(payload(a, "load")).toEqual({ sessionId: "dot-independent" });
  expect(sent(a, "list")).toHaveLength(1);
});
