import { expect, test, type App, type OpenOptions, type StubRequest } from "nsh/test";
import { endpoint, network, openWeb, payload, sent, storageOf, type Fixtures } from "./helpers";
import type { Message, Workspace } from "../../src/domain";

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
function historyRoutes(items: Fixture[]): Fixtures {
  const key = "POST " + endpoint;
  const read = (r: StubRequest) => {
    const { sessionId, cursor, query, index } = JSON.parse(r.body ?? "{}");
    const messages = items.find((item) => item.id === sessionId)!.messages;
    const size = 64;
    const page = (start: number) => ({
      sessionId, status: "idle",
      messages: messages.slice(start, start + size),
      older: start ? String(Math.max(0, start - size)) : undefined,
      newer: start + size < messages.length ? String(start + size) : undefined,
    });
    const last = Math.floor((messages.length - 1) / size) * size;
    return { messages, page, sessionId, query, index, offset: cursor ? Number(cursor) : last };
  };
  return {
    [key + "load"]: r => {
      const { page, offset } = read(r);
      return { body: page(offset) };
    },
    [key + "search"]: r => {
      const { page, messages, query, index } = read(r);
      const matches = messages.filter(m => m.text.includes(query));
      const row = messages.indexOf(matches[index]);
      const start = row - row % 64;
      return { body: { ...page(start), total: matches.length, index, focus: row - start } };
    },
    [key + "export"]: r => {
      const { sessionId, messages } = read(r);
      return { body: { sessionId, messages } };
    },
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
      ...historyRoutes(items),
      ["POST " + endpoint + "prepare"]: (r) => {
        let id = "";
        try {
          id = JSON.parse(r.body ?? "{}").sessionId ?? "";
        } catch {
          id = "";
        }
        return { body: { sessionId: id || "session-a" } };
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

function firstVisible(a: App) {
  const found = a.texts().find(t => t.includes(" 条") && a.layout("text:" + t)?.clipped === false);
  if (!found) throw Error("没有可见的消息");
  return found;
}
const list = "id:conversation";
async function firstRow(a: App) {
  await a.scroll(list, -2_000_000);
  await a.wait(200);
}

test("上万条消息直接打开末尾，滚到开头后回收尾部行", async () => {
  const a = await launch([conversation("工作日志", 12000)]);
  expect(a.layout("text:工作日志 第 12000 条")?.clipped).toBe(false);
  expect(a.shows("text:工作日志 第 1 条")).toBe(false);
  expect(a.shows("text:工作日志 第 6000 条")).toBe(false);
  expect(sent(a, "load")).toHaveLength(1);
  expect(sent(a, "search")).toHaveLength(0);
  expect(sent(a, "export")).toHaveLength(0);
  await firstRow(a);
  // The headless drag continues across appends. A fast first response can
  // reach a second edge before the gesture ends, so verify the whole chain.
  const cursors = sent(a, "load").slice(1).map(r => JSON.parse(r.body ?? "{}").cursor);
  expect(cursors[0]).toBe("11904");
  for (let i = 1; i < cursors.length; i++) expect(cursors[i]).toBe(String(11904 - i * 64));
  expect(a.shows("text:工作日志 第 1 条")).toBe(false);
  const visible = firstVisible(a);
  expect(visible.startsWith("工作日志 第 119")).toBe(true);
  expect(a.shows("text:工作日志 第 12000 条")).toBe(false);
  expect(a.texts().length).toBeLessThan(120);
  await a.press("回到底部");
  await a.wait(200);
  expect(a.layout("text:工作日志 第 12000 条")?.clipped).toBe(false);
  expect(a.shows("回到底部")).toBe(false);
});

test("跨万条历史查找首中尾与循环跳转时只渲染邻近行", async () => {
  const history = conversation("工作日志", 12000);
  for (const i of [0, 5999, 11999]) history.messages[i].text += " 核验点";
  const a = await launch([history]);
  await a.keyboard.press("mod+f");
  await a.type("查找聊天内容", "核验点");
  for (const n of [1, 6000, 12000, 1]) {
    await a.wait(200);
    expect(a.layout("text:工作日志 第 " + n + " 条 核验点")?.clipped).toBe(false);
    expect(a.texts().length).toBeLessThan(120);
    await a.press("下一个结果");
  }
  await a.press("上一个结果");
  await a.wait(200);
  expect(a.layout("text:工作日志 第 1 条 核验点")?.clipped).toBe(false);
  await a.press("关闭查找");
  await a.press("回到底部");
  await a.wait(200);
  expect(a.layout("text:工作日志 第 12000 条 核验点")?.clipped).toBe(false);
});

test("从历史页切换聊天后单独打开最新消息，不继承加载范围", async () => {
  const a = await launch();
  await firstRow(a);
  expect(a.shows("回到底部")).toBe(true);
  await a.press("label:评审纪要 >> nth=0");
  await a.wait(250);
  expect(a.layout("text:评审纪要 第 60 条")?.clipped).toBe(false);
  expect(a.shows("text:评审纪要 第 1 条")).toBe(false);
  expect(a.shows("回到底部")).toBe(false);
  await a.press("label:简报 >> nth=0");
  await a.wait(250);
  expect(a.layout("text:简报 第 1 条")?.clipped).toBe(false);
  await a.press("label:工作日志 >> nth=0");
  await a.wait(250);
  expect(a.layout("text:工作日志 第 96 条")?.clipped).toBe(false);
  expect(a.shows("text:工作日志 第 41 条")).toBe(false);
  await a.scroll(list, -380);
  await a.wait(200);
  expect(a.shows("回到底部")).toBe(true);
});

test("流式回复追加和收尾保留主动上翻后的视口", async () => {
  const a = await launch();
  await a.type("消息", "请核实上文");
  await a.press("发送");
  await a.waitFor("停止生成");
  await firstRow(a);
  const anchor = firstVisible(a);
  const top = y(a, anchor);
  expect(top).toBeGreaterThan(0);
  expect(a.shows("回到底部")).toBe(true);
  await a.wait(3000);
  expect(a.shows("停止生成")).toBe(false);
  expect(y(a, anchor)).toBe(top);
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
    [key + "prepare"]: { body: { sessionId: "工作日志" } },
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
  await firstRow(a);
  const anchor = firstVisible(a);
  const top = y(a, anchor);
  expect(top).toBeGreaterThan(0);
  expect(a.shows("回到底部")).toBe(true);
  await a.wait(650);
  expect(y(a, anchor)).toBe(top);
  await a.wait(650);
  expect(a.shows("停止生成")).toBe(false);
  expect(y(a, anchor)).toBe(top);
  await a.press("回到底部");
  await a.wait(100);
  expect(a.shows("回到底部")).toBe(false);
});

test("阅读旧消息时主动发送新请求应跟进这轮回复", async () => {
  const a = await launch();
  await firstRow(a);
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
      ...historyRoutes([history]),
    }),
  });
  await a.press("打开侧栏");
  await a.press("label:排版 >> nth=0");
  await a.wait(250);
  await a.keyboard.press("mod+f");
  await a.type("查找聊天内容", "第 22 条");
  await a.wait(200);
  const top = y(a, "排版 第 22 条");
  expect(top).toBeGreaterThan(0);
  await a.wait(300);
  expect(Math.abs(y(a, "排版 第 22 条") - top)).toBeLessThan(1);
  await a.press("关闭查找");
  await a.press("回到底部");
  await a.wait(200);
  await a.type("消息", "写一份多行提纲。".repeat(32));
  await a.wait(200);
  expect(a.layout("text:排版 第 37 条")?.clipped).toBe(false);
  expect(a.shows("回到底部")).toBe(false);
});

test("长会话导出按页预览，复制保留页外的开头和结尾", async () => {
  const a = await launch([conversation("工作日志", 12000)]);
  expect(sent(a, "export")).toHaveLength(0);
  await a.press("分享聊天");
  await a.waitFor("下一页预览");
  expect(sent(a, "export")).toHaveLength(1);
  const before = a.texts().join("");
  expect(before.includes("工作日志 第 1 条")).toBe(true);
  expect(before.length).toBeLessThan(8000);
  await a.press("下一页预览");
  expect(a.texts().join("").includes("工作日志 第 1 条")).toBe(false);
  await a.press("上一页预览");
  expect(a.texts().join("").includes("工作日志 第 1 条")).toBe(true);
  await a.press("复制 Markdown");
  expect(a.clipboard()).toContain("工作日志 第 1 条");
  expect(a.clipboard()).toContain("工作日志 第 12000 条");
});

test("列表回收时旧消息的思考展开状态不会泄露到其他行", async () => {
  const history = conversation("工作日志", 480);
  for (let i = 0; i < history.messages.length; i += 2) history.messages[i].thought = "内部摘要 " + i;
  const a = await launch([history]);
  await a.press("查看思考 >> nth=0");
  expect(a.shows("收起思考")).toBe(true);
  const summary = a.texts().find(s => s.startsWith("内部摘要 "));
  expect(!!summary).toBe(true);
  await a.keyboard.press("mod+f");
  await a.type("查找聊天内容", "第 1 条");
  await a.wait(200);
  expect(a.layout("text:工作日志 第 1 条")?.clipped).toBe(false);
  expect(a.shows("text:内部摘要 0")).toBe(false);
  // Spare cells may stay mounted but must never display another row's detail.
  for (const text of a.texts().filter(s => s.startsWith("内部摘要 "))) {
    expect(text).toBe(summary);
    expect(a.layout("text:" + text)?.clipped).toBe(true);
  }
});

test("慢查找不能覆盖新关键词，关闭后不再接受结果", async () => {
  const a = await launch(sample, {}, {
    ["POST " + endpoint + "search"]: r => {
      const { sessionId, query } = JSON.parse(r.body ?? "{}");
      const delay = query === "快" ? 0 : 1000;
      const messages = [{ role: "assistant", text: query + "的命中行" }];
      return { delay, body: { sessionId, messages, total: 1, index: 0, focus: 0, excerpt: "预览外" + query } };
    },
  });
  await a.keyboard.press("mod+f");
  await a.type("查找聊天内容", "慢");
  await a.wait(180);
  expect(sent(a, "search")).toHaveLength(1);
  await a.clear("查找聊天内容");
  await a.type("查找聊天内容", "快");
  await a.waitFor("快的命中行");
  await a.wait(1200);
  expect(a.shows("慢的命中行")).toBe(false);
  expect(a.texts().join("")).toContain("预览外快");
  await a.clear("查找聊天内容");
  await a.type("查找聊天内容", "迟");
  await a.wait(180);
  await a.press("关闭查找");
  await a.wait(1200);
  expect(a.shows("迟的命中行")).toBe(false);
  expect(a.shows("快的命中行")).toBe(true);
  await a.press("回到底部");
  await a.wait(200);
  expect(a.layout("text:工作日志 第 96 条")?.clipped).toBe(false);
});

test("搜索失败可原地重试，无命中不丢掉阅读位置", async () => {
  let first = true;
  const a = await launch(sample, {}, {
    ["POST " + endpoint + "search"]: () => {
      if (first) {
        first = false;
        return { status: 503, body: { error: "搜索暂不可用" } };
      }
      return { body: { sessionId: "工作日志", total: 0, index: 0, focus: -1, messages: [] } };
    },
  });
  await a.keyboard.press("mod+f");
  await a.type("查找聊天内容", "工作日志");
  await a.waitFor("搜索暂不可用");
  await a.press("重试本次读取");
  await a.waitFor("无结果");
  expect(sent(a, "search")).toHaveLength(2);
  expect(sent(a, "load")).toHaveLength(1);
  expect(a.layout("text:工作日志 第 96 条")?.clipped).toBe(false);
});

test("切换会话取消翻页，过期响应不影响下次打开", async () => {
  const a = await launch(sample, {}, {
    ["POST " + endpoint + "load"]: r => {
      const { sessionId, cursor } = JSON.parse(r.body ?? "{}");
      const messages = sample.find(item => item.id === sessionId)!.messages.slice(-32);
      const result = { sessionId, messages, older: "cursor" };
      return cursor ? { delay: 1500, body: { sessionId, messages: [{ role: "user", text: "过期历史" }] } }
        : { body: result };
    },
  });
  await firstRow(a);
  expect(sent(a, "load")).toHaveLength(2);
  await a.press("label:评审纪要 >> nth=0");
  await a.waitFor("评审纪要 第 60 条");
  await a.press("label:工作日志 >> nth=0");
  await a.wait(1800);
  expect(a.shows("过期历史")).toBe(false);
  expect(sent(a, "load")).toHaveLength(4);
  expect(a.layout("text:工作日志 第 96 条")?.clipped).toBe(false);
});

test("复用工具卡时按消息重置展开状态，即使两个回合具有相同调用标识", async () => {
  const history = conversation("工作日志", 128);
  for (const n of [0, 126]) {
    history.messages[n].tools = [{ id: "read", name: "Read", status: "completed", output: "回读结果 " + n }];
  }
  const a = await launch([history]);
  await a.press("工具 Read · 完成");
  await a.waitFor("回读结果 126");
  await a.keyboard.press("mod+f");
  await a.type("查找聊天内容", "第 1 条");
  await a.wait(250);
  expect(a.layout("text:工作日志 第 1 条")?.clipped).toBe(false);
  expect(a.shows("回读结果 0")).toBe(false);
  await a.press("工具 Read · 完成");
  await a.waitFor("回读结果 0");
});

test("旧页请求失败保留当前页，重试沿用同一游标", async () => {
  let calls = 0;
  const a = await launch(sample, {}, {
    ["POST " + endpoint + "load"]: r => {
      const { sessionId, cursor } = JSON.parse(r.body ?? "{}");
      const messages = sample[0].messages;
      if (!cursor) return { body: { sessionId, older: "previous", messages: messages.slice(64) } };
      if (!calls++) return { status: 503, body: { error: "暂时无法读取上一页" } };
      return { body: { sessionId, messages: messages.slice(0, 64) } };
    },
  });
  await firstRow(a);
  await a.waitFor("暂时无法读取上一页");
  expect(a.shows("工作日志 第 65 条")).toBe(true);
  await a.press("重试本次读取");
  await a.wait(250);
  expect(sent(a, "load")).toHaveLength(3);
  expect(payload(a, "load").cursor).toBe("previous");
  await firstRow(a);
  expect(a.layout("text:工作日志 第 1 条")?.clipped).toBe(false);
});
