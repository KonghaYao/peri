import { expect, test } from "nsh/test";
import { choices, endpoint, frame, info, network, openWeb, payload, sent, webHeaders, workspaceKey } from "./helpers";

const dotId = "dot-1";
const templates = [
  "审查最近的改动，按优先级列出发现与验证步骤。",
  "先制定实现计划，标出各阶段的验收标准。",
  "根据已选来源整理摘要，标明暂时没有证据的结论。",
];

function opened(extra = {}) {
  return openWeb({
    network: network({
      ["POST " + endpoint + "dot"]: { body: { sessionId: dotId, recovered: false } },
      ["POST " + endpoint + "load"]: { body: { sessionId: dotId, status: "idle", messages: [{ role: "user", text: "dot 历史" }] } },
      ["POST " + endpoint + "prepare"]: { body: { ...choices, sessionId: dotId } },
      ...extra,
    }),
  });
}

test("dot 打开为独立会话视图，可读取历史、发送并显示工具卡片", async () => {
  const stream =
    frame({ type: "session", sessionId: dotId }) +
    frame({
      type: "tool",
      phase: "start",
      id: "t1",
      name: "Read",
      kind: "read",
      status: "in_progress",
      rawInput: { file_path: "README.md" },
    }) +
    frame({
      type: "tool",
      phase: "end",
      id: "t1",
      name: "Read",
      kind: "read",
      status: "completed",
      rawInput: { file_path: "README.md" },
      output: "内容",
    }) +
    frame({ type: "delta", text: "已读取" }) +
    frame({ type: "done", sessionId: dotId, stopReason: "end_turn", text: "已读取" });
  const a = await opened({
    ["POST " + endpoint + "send"]: { body: stream },
  });
  await a.press("dot");
  await a.waitFor("dot 历史");
  expect(sent(a, "dot")).toHaveLength(1);
  expect(payload(a, "load")).toEqual({ sessionId: dotId });
  expect(a.shows("dot 模板")).toBe(true);
  expect(a.shows("dot · 任务助手")).toBe(false);

  await a.type("消息", "继续 dot 的工作");
  await a.press("发送");
  await a.waitFor("复制回复");
  expect(payload(a, "send")).toMatchObject({ sessionId: dotId, text: "继续 dot 的工作" });
  await a.waitFor("label:工具 Read · 完成");
  expect(a.shows("dot 历史")).toBe(true);

  await a.wait(300);
  const raw = a.storage()[workspaceKey];
  expect(raw).not.toContain(dotId);
  expect(raw).not.toContain("dot 历史");
  expect(raw).not.toContain("已读取");
  const saved = JSON.parse(raw);
  expect(saved.sessions[dotId]).toBe(undefined);
  expect(JSON.stringify(saved)).not.toContain("dot 历史");
});

test("dot 模板只在会话内提供，点击后写入草稿", async () => {
  const a = await opened();
  await a.press("dot");
  await a.waitFor("dot 历史");
  await a.press("label:" + templates[0]);
  expect(a.value("消息")).toBe(templates[0]);
  for (const item of templates.slice(1)) expect(a.shows(item)).toBe(true);
});

test("dot 历史读取失败时显示错误并可重试", async () => {
  const a = await openWeb({
    network: network({
      ["POST " + endpoint + "dot"]: { body: { sessionId: dotId, recovered: false } },
      ["POST " + endpoint + "load"]: { status: 502, body: { error: "dot 历史暂时不可用" } },
    }),
  });
  await a.press("dot");
  await a.waitFor("dot 历史暂时不可用");
  expect(a.shows("重试读取历史")).toBe(true);
  expect(a.shows("dot 模板")).toBe(true);
});

test("dot 失效时提示并切换到新会话", async () => {
  const a = await openWeb({
    network: network({
      ["POST " + endpoint + "dot"]: { body: { sessionId: "dot-new", recovered: true } },
      ["POST " + endpoint + "load"]: { body: { sessionId: "dot-new", status: "idle", messages: [{ role: "user", text: "新 dot 历史" }] } },
    }),
  });
  await a.press("dot");
  await a.wait(80);
  expect(a.shows("dot 会话已失效，已新建")).toBe(true);
  await a.waitFor("新 dot 历史");
  expect(payload(a, "load")).toEqual({ sessionId: "dot-new" });
});

test("dot 配置损坏时显示明确错误且不打开会话", async () => {
  const message = "dot 配置文件不可用，未做任何修改：/tmp/peri-nsh/workspaces.json（不是有效的 JSON）";
  const a = await openWeb({
    network: network({
      ["POST " + endpoint + "dot"]: { status: 500, body: { error: message } },
    }),
  });
  await a.press("dot");
  await a.wait(80);
  expect(a.shows(message)).toBe(true);
  expect(a.shows("dot 模板")).toBe(false);
  expect(sent(a, "load")).toHaveLength(0);
  expect(sent(a, "send")).toHaveLength(0);
  expect(a.shows("SuperAgent")).toBe(true);
});

test("再次打开 dot 复用同一会话并刷新历史", async () => {
  const a = await opened();
  await a.press("dot");
  await a.waitFor("dot 历史");
  await a.press("返回项目");
  await a.press("dot");
  await a.waitFor("dot 历史");
  expect(sent(a, "dot")).toHaveLength(2);
  expect(sent(a, "load")).toHaveLength(2);
  expect(a.shows("dot 模板")).toBe(true);
});

test("刷新页面后 dot 仍使用同一会话", async () => {
  const first = await opened();
  await first.press("dot");
  await first.waitFor("dot 历史");
  const second = await openWeb({
    storage: first.storage(),
    network: network({
      ["POST " + endpoint + "info"]: { headers: webHeaders, body: { ...info, dotSessionId: dotId } },
      ["POST " + endpoint + "dot"]: { body: { sessionId: dotId, recovered: false } },
      ["POST " + endpoint + "load"]: { body: { sessionId: dotId, status: "idle", messages: [{ role: "user", text: "刷新后的历史" }] } },
    }),
  });
  await second.press("dot");
  await second.waitFor("刷新后的历史");
  expect(payload(second, "load")).toEqual({ sessionId: dotId });
  expect(second.storage()[workspaceKey]).not.toContain(dotId);
});
