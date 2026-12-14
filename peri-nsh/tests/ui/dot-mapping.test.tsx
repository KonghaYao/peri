import { expect, test } from "nsh/test";
import { workspace } from "../../src/domain";
import { endpoint, info, network, openWeb, storageOf, webHeaders, workspaceKey } from "./helpers";

const rows = [
  { sessionId: "private-dot", title: "助手会话" },
  { sessionId: "kept", title: "已有会话" },
  { sessionId: "found", title: "待导入会话" },
];

test("dot 映射不可用时保留已归属会话并暂停导入，刷新恢复后排除 dot", async () => {
  const saved = workspace();
  saved.sessions.kept = { project: "default" };
  let readable = false;
  const unavailable = { dotSessionId: "", dotUnavailable: true };
  const a = await openWeb({
    storage: storageOf(saved),
    network: network({
      ["POST " + endpoint + "info"]: { headers: webHeaders, body: { ...info, ...unavailable } },
      ["POST " + endpoint + "list"]: () => ({
        body: { sessions: rows, ...(readable ? { dotSessionId: "private-dot" } : unavailable) },
      }),
    }),
  });
  expect(a.shows("已有会话")).toBe(true);
  expect(a.shows("助手会话")).toBe(false);
  expect(a.shows("待导入会话")).toBe(false);
  await a.press("更多");
  await a.press("Peri 会话");
  await a.press("刷新 Peri 会话");
  await a.wait(300);
  expect(JSON.parse(a.storage()[workspaceKey]).sessions).toEqual(saved.sessions);
  readable = true;
  await a.press("刷新 Peri 会话");
  await a.waitFor("待导入会话");
  await a.wait(300);
  expect(a.shows("助手会话")).toBe(false);
  expect(JSON.parse(a.storage()[workspaceKey]).sessions).toEqual({
    kept: { project: "default" }, found: { project: "default" },
  });
});

test("dot 在连接与列表之间创建，最新映射阻止导入并移除误存的归属", async () => {
  const saved = workspace();
  saved.sessions["private-dot"] = { project: "default" };
  const a = await openWeb({
    storage: storageOf(saved),
    network: network({
      ["POST " + endpoint + "info"]: { headers: webHeaders, body: { ...info, dotSessionId: "" } },
      ["POST " + endpoint + "list"]: { body: { sessions: rows, dotSessionId: "private-dot" } },
    }),
  });
  await a.wait(300);
  expect(a.shows("助手会话")).toBe(false);
  expect(a.shows("待导入会话")).toBe(true);
  expect(a.storage()[workspaceKey]).not.toContain("private-dot");
});
