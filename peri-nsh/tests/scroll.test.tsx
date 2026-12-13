import { expect, test, type App, type OpenOptions, type StubRequest } from "nsh/test";
import { endpoint, network, openWeb, storageOf, type Fixtures } from "./helpers";
import type { Message, Workspace } from "../domain";

const project = { id: "work", title: "工作台", instructions: "" };
type Fixture = { id: string; title: string; messages: Message[] };
const conversation = (id: string, count: number): Fixture => ({
  id,
  title: id,
  messages: Array.from({ length: count }, (_, i) => ({
    role: i % 2 ? "user" : "assistant",
    text: id + " 第 " + (i + 1) + " 条",
  })),
});
const sample = [conversation("工作日志", 96), conversation("评审纪要", 60), conversation("简报", 2)];
const frame = (value: object) => JSON.stringify(value) + "\n";
function replyFor(id: string) {
  return {
    body: frame({ type: "session", sessionId: id }),
    parts: [
      {
        body: frame({ type: "done", sessionId: id, stopReason: "end_turn", text: "结果" }),
        delay: 2000,
      },
    ],
  };
}

function workspaceFor(items: Fixture[]): Workspace {
  return {
    version: 2,
    project: "work",
    projects: [project],
    sources: [],
    drafts: {},
    profile: "Ki",
    sessions: Object.fromEntries(items.map((item) => [item.id, { project: "work" }])),
  };
}
function listFor(items: Fixture[]) {
  return {
    sessions: items.map((item) => ({
      sessionId: item.id,
      title: item.title,
      updatedAt: new Date(1234567890000).toISOString(),
    })),
  };
}
function loadFor(items: Fixture[]) {
  return (r: StubRequest) => {
    let id = "";
    try {
      id = JSON.parse(r.body ?? "{}").sessionId ?? "";
    } catch {
      id = "";
    }
    return { body: { messages: items.find((item) => item.id === id)?.messages ?? [] } };
  };
}
async function launch(
  items: Fixture[] = sample,
  options: OpenOptions = {},
  extra: Fixtures = {},
) {
  const a = await openWeb({
    width: 1365,
    height: 900,
    ...options,
    storage: storageOf(workspaceFor(items)),
    network: network({
      ["POST " + endpoint + "list"]: { body: listFor(items) },
      ["POST " + endpoint + "load"]: loadFor(items),
      ["POST " + endpoint + "prepare"]: (r) => {
        let id = "";
        try {
          id = JSON.parse(r.body ?? "{}").sessionId ?? "";
        } catch {
          id = "";
        }
        return { body: { models: [], efforts: [], model: "", effort: "", sessionId: id || "session-a" } };
      },
      ["POST " + endpoint + "send"]: (r) => {
        let id = "";
        try {
          id = JSON.parse(r.body ?? "{}").sessionId ?? "";
        } catch {
          id = "";
        }
        return replyFor(id || "session-a");
      },
      ...extra,
    }),
  });
  await a.press("打开 工作日志");
  await a.wait(250);
  return a;
}
function y(a: App, selector: string) {
  const layout = a.layout("text:" + selector);
  if (!layout) throw Error("找不到消息 · " + selector);
  return layout.y;
}

test("显示更早的消息保持首个已读段落位置", async () => {
  const a = await launch();
  expect(a.layout("text:工作日志 第 96 条")?.clipped).toBe(false);
  await a.scroll("较早消息", -4000);
  await a.wait(200);
  const top = y(a, "工作日志 第 81 条");
  expect(top).toBeGreaterThan(0);
  await a.press("较早消息");
  await a.wait(200);
  expect(a.shows("text:工作日志 第 41 条")).toBe(true);
  expect(y(a, "工作日志 第 81 条")).toBe(top);
});

test("翻至最后一页移除加载按钮，不移动读者所在行", async () => {
  const a = await launch();
  for (const n of [81, 41]) {
    await a.scroll("较早消息", -10000);
    await a.wait(200);
    const top = y(a, "工作日志 第 " + n + " 条");
    expect(top).toBeGreaterThan(0);
    await a.press("较早消息");
    await a.wait(200);
    expect(y(a, "工作日志 第 " + n + " 条")).toBe(top);
  }
  expect(a.shows("较早消息")).toBe(false);
  await a.scroll("text:工作日志 第 1 条", -10000);
  await a.wait(200);
  expect(a.layout("text:工作日志 第 1 条")?.clipped).toBe(false);
  await a.press("回到底部");
  await a.wait(200);
  expect(a.layout("text:工作日志 第 96 条")?.clipped).toBe(false);
  expect(a.shows("回到底部")).toBe(false);
});

test("从历史页切换聊天后单独打开最新消息，不继承加载范围", async () => {
  const a = await launch();
  await a.scroll("较早消息", -4000);
  await a.wait(200);
  await a.press("较早消息");
  await a.wait(200);
  expect(a.shows("回到底部")).toBe(true);
  await a.press("label:评审纪要 >> nth=0");
  await a.wait(250);
  expect(a.layout("text:评审纪要 第 60 条")?.clipped).toBe(false);
  expect(a.shows("text:评审纪要 第 41 条")).toBe(false);
  expect(a.shows("回到底部")).toBe(false);
  await a.press("label:简报 >> nth=0");
  await a.wait(250);
  expect(a.layout("text:简报 第 1 条")?.clipped).toBe(false);
  expect(a.shows("较早消息")).toBe(false);
  await a.press("label:工作日志 >> nth=0");
  await a.wait(250);
  expect(a.layout("text:工作日志 第 96 条")?.clipped).toBe(false);
  expect(a.shows("text:工作日志 第 41 条")).toBe(false);
  await a.scroll("较早消息", -380);
  await a.wait(200);
  expect(a.shows("回到底部")).toBe(true);
});

test("流式回复追加和收尾保留主动上翻后的视口", async () => {
  const a = await launch();
  await a.type("消息", "请核实上文");
  await a.press("发送");
  await a.waitFor("停止生成");
  await a.scroll("较早消息", -4000);
  await a.wait(100);
  const top = y(a, "工作日志 第 82 条");
  expect(top).toBeGreaterThan(0);
  expect(a.shows("回到底部")).toBe(true);
  await a.wait(3000);
  expect(a.shows("停止生成")).toBe(false);
  expect(y(a, "工作日志 第 82 条")).toBe(top);
  await a.press("回到底部");
  await a.wait(100);
  expect(a.shows("回到底部")).toBe(false);
});

test("长回复流式增长时跟到底部，手动回看时保持位置", async () => {
  const key = "POST " + endpoint;
  const items = [conversation("工作日志", 96)];
  const frame = (event: object) => JSON.stringify(event) + "\n";
  const body = "模拟长回复，在生成期间追加多行文字。\n".repeat(54);
  const delta = frame({ type: "delta", text: body });
  const a = await launch(items, {}, {
    [key + "prepare"]: { body: { sessionId: "工作日志", models: [], efforts: [], model: "", effort: "" } },
    [key + "send"]: {
      body: frame({ type: "session", sessionId: "工作日志" }),
      parts: [
        { body: delta, delay: 400 },
        { body: delta, delay: 600 },
        {
          body: frame({ type: "done", text: body + body, sessionId: "工作日志", stopReason: "end_turn" }),
          delay: 500,
        },
      ],
    },
  });
  await a.type("消息", "请详细解释");
  await a.press("发送");
  await a.waitFor("停止生成");
  await a.wait(500);
  expect(a.texts().join("").includes("多行文字")).toBe(true);
  expect(a.shows("回到底部")).toBe(false);
  await a.scroll("较早消息", -8000);
  await a.wait(100);
  const top = y(a, "工作日志 第 82 条");
  expect(top).toBeGreaterThan(0);
  expect(a.shows("回到底部")).toBe(true);
  await a.press("较早消息");
  await a.wait(650);
  expect(y(a, "工作日志 第 82 条")).toBe(top);
  await a.wait(650);
  expect(a.shows("停止生成")).toBe(false);
  expect(y(a, "工作日志 第 82 条")).toBe(top);
  await a.press("回到底部");
  await a.wait(100);
  expect(a.shows("回到底部")).toBe(false);
});

test("阅读旧消息时主动发送新请求应跟进这轮回复", async () => {
  const a = await launch();
  await a.scroll("较早消息", -4000);
  await a.wait(100);
  expect(a.shows("回到底部")).toBe(true);
  await a.type("消息", "请归纳报告");
  await a.press("发送");
  await a.waitFor("停止生成");
  await a.wait(200);
  expect(a.layout("text:请归纳报告")?.clipped).toBe(false);
  expect(a.shows("回到底部")).toBe(false);
});

test("窄屏加载混排历史时保留锚点，输入框增高后仍能看到最新消息", async () => {
  const history = conversation("排版", 37);
  for (let i = 0; i < 21; i++) {
    history.messages[i].text =
      i % 2
        ? "请核对这段较长的记录。".repeat(2 + (i % 4))
        : "**小节 " + i + "**\n\n- 检查目标\n- 确认进度\n\n" + "早期记录包含多行正文。".repeat(1 + (i % 5));
  }
  const a = await openWeb({
    width: 390,
    height: 844,
    storage: storageOf(workspaceFor([history])),
    network: network({
      ["POST " + endpoint + "list"]: { body: listFor([history]) },
      ["POST " + endpoint + "load"]: loadFor([history]),
    }),
  });
  await a.press("打开侧栏");
  await a.press("label:排版 >> nth=0");
  await a.wait(250);
  await a.scroll("较早消息", -4500);
  await a.wait(200);
  const top = y(a, "排版 第 22 条");
  expect(top).toBeGreaterThan(0);
  await a.press("较早消息");
  await a.wait(300);
  expect(a.shows("较早消息")).toBe(false);
  expect(Math.abs(y(a, "排版 第 22 条") - top)).toBeLessThan(1);
  await a.press("回到底部");
  await a.wait(200);
  await a.type("消息", "写一份多行提纲。".repeat(32));
  await a.wait(200);
  expect(a.layout("text:排版 第 37 条")?.clipped).toBe(false);
  expect(a.shows("回到底部")).toBe(false);
});
