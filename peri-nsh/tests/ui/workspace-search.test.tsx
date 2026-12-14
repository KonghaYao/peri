import { expect, test } from "nsh/test";
import { endpoint, fixture, network, openWeb, payload, sent, storageOf } from "./helpers";

const route = "POST " + endpoint;
const sessionId = "example-2";
const tail = { role: "assistant", text: "最后一条" };
const first = { role: "user", text: "远端第一条" };
const page = {
  sessionId,
  status: "idle",
  older: "previous",
  messages: [...Array.from({ length: 63 }, (_, i) => ({ ...tail, text: "第 " + i + " 条" })), tail],
};

test("全局搜索先显示标题，访问过的聊天正文由后端查找并跳到第一处", async () => {
  const a = await openWeb({
    network: network({
      [route + "load"]: { body: page },
      [route + "contains"]: { body: { sessionId, matched: true } },
      [route + "search"]: {
        body: { sessionId, index: 0, total: 1, focus: 0, messages: [first] },
      },
    }),
  });
  await a.press("打开 Peri登录对接问题");
  await a.waitFor(tail.text);
  await a.press("返回项目");
  await a.press("收起侧栏");
  await a.keyboard.press("mod+k");
  await a.type("搜索内容", "测试修复");
  expect(a.shows("测试修复计划")).toBe(true);
  await a.clear("搜索内容");
  await a.type("搜索内容", " 远端");
  await a.wait(100);
  expect(sent(a, "contains").length).toBe(0);
  await a.type("搜索内容", "第一条 ");
  await a.waitFor("聊天正文中有匹配");
  expect(sent(a, "contains").length).toBe(1);
  expect(payload(a, "contains")).toEqual({ sessionId, query: first.text });
  expect(sent(a, "load").length).toBe(1);
  expect(sent(a, "export").length).toBe(0);
  await a.press("Peri登录对接问题");
  await a.waitUntil(() => a.texts().includes(first.text));
  expect(payload(a, "search")).toEqual({ sessionId, query: first.text, index: 0 });
  expect(a.value("查找聊天内容")).toBe(first.text);
});

test("新关键词和关闭搜索都会取消上一批请求，过期结果不可见", async () => {
  const a = await openWeb({
    network: network({
      [route + "contains"]: r => {
        const { query } = JSON.parse(r.body ?? "{}");
        return { delay: query === "旧" ? 1000 : 0, body: { sessionId, matched: query === "旧" } };
      },
    }),
  });
  await a.press("打开 Peri登录对接问题");
  await a.waitFor("先检查本地回调。");
  await a.keyboard.press("mod+k");
  await a.type("搜索内容", "旧");
  await a.wait(300);
  expect(sent(a, "contains").length).toBe(1);
  await a.clear("搜索内容");
  await a.type("搜索内容", "新词");
  await a.waitFor("没有找到匹配项");
  await a.wait(1100);
  expect(a.shows("聊天正文中有匹配")).toBe(false);
  await a.type("搜索内容", "关闭前");
  await a.keyboard.press("escape");
  await a.wait(400);
  expect(sent(a, "contains").length).toBe(2);
});

test("全局正文查找每批十二个会话，最多两个并发，继续才查下一批", async () => {
  let requests = 0;
  const sessions = Array.from({ length: 13 }, (_, n) => ({ sessionId: "id" + n, title: "工作记录 " + n }));
  const workspace = fixture();
  workspace.sessions = Object.fromEntries(sessions.map(s => [s.sessionId, { project: "super" }]));
  const a = await openWeb({
    storage: storageOf(workspace),
    network: network({
      [route + "list"]: { body: { sessions } },
      [route + "contains"]: (r) => {
        const id = JSON.parse(r.body ?? "{}").sessionId;
        return { delay: 500, body: { sessionId: requests++ === 0 ? "wrong" : id, matched: false } };
      },
    }),
  });
  for (const item of sessions) {
    if (!a.shows("打开 " + item.title)) await a.press("更多聊天");
    await a.press("打开 " + item.title);
    await a.press("返回项目");
  }
  await a.keyboard.press("mod+k");
  await a.type("搜索内容", "未提及的词");
  await a.wait(300);
  expect(sent(a, "contains").length).toBe(2);
  await a.waitFor("继续搜索聊天正文", { timeout: 4500 });
  expect(a.shows("重试搜索")).toBe(true);
  expect(sent(a, "contains").length).toBe(12);
  await a.press("继续搜索聊天正文");
  await a.waitFor("重试搜索");
  expect(sent(a, "contains").length).toBe(13);
  await a.press("重试搜索");
  await a.waitFor("没有找到匹配项");
  expect(sent(a, "contains").length).toBe(14);
  expect(JSON.parse(sent(a, "contains")[0].body ?? "{}")).toEqual(payload(a, "contains"));
  expect(sent(a, "load").length).toBe(13);
});

test("完整的小会话直接分享，显式导出分页会话才读取全文且不替换尾页", async () => {
  const a = await openWeb({
    network: network({
      [route + "load"]: r => {
        const id = JSON.parse(r.body ?? "{}").sessionId;
        return { body: id === sessionId ? page : { sessionId: id, status: "idle", messages: [tail] } };
      },
      [route + "export"]: { delay: 400, body: { sessionId, messages: [first, tail] } },
    }),
  });
  await a.press("打开 架构审查报告");
  await a.waitFor(tail.text);
  await a.press("分享聊天");
  await a.press("复制 Markdown");
  expect(a.clipboard()).toContain(tail.text);
  await a.keyboard.press("escape");
  await a.press("返回项目");
  await a.press("打开 Peri登录对接问题");
  await a.waitFor(tail.text);
  expect(sent(a, "export").length).toBe(0);
  await a.press("分享聊天");
  expect(a.shows("复制 Markdown")).toBe(false);
  await a.waitFor("复制 Markdown");
  expect(payload(a, "export")).toEqual({ sessionId });
  await a.press("复制 Markdown");
  expect(a.clipboard()).toContain(first.text);
  expect(a.clipboard()).toContain(tail.text);
  await a.keyboard.press("escape");
  expect(a.shows(first.text)).toBe(false);
  expect(a.shows(tail.text)).toBe(true);
  expect(JSON.stringify(a.storage())).not.toContain(first.text);
});

test("拒绝错配的导出，重试成功才可分享", async () => {
  let count = 0;
  const a = await openWeb({
    network: network({
      [route + "load"]: { body: page },
      [route + "export"]: () => ({
        body: { sessionId: count++ ? sessionId : "wrong", messages: [first, tail] },
      }),
    }),
  });
  await a.press("打开 Peri登录对接问题");
  await a.waitFor(tail.text);
  await a.press("分享聊天");
  await a.waitFor("重试导出");
  expect(a.shows("复制 Markdown")).toBe(false);
  await a.press("重试导出");
  await a.waitFor("复制 Markdown");
  await a.press("复制 Markdown");
  expect(a.clipboard()).toContain(first.text);
});

test("未打开聊天的正文只在明确要求时检索，保留项目归属限制", async () => {
  const a = await openWeb();
  await a.keyboard.press("mod+k");
  await a.type("搜索内容", "测试远端索引");
  await a.wait(700);
  expect(sent(a, "contains").length).toBe(0);
  await a.press("搜索未打开的聊天正文");
  await a.waitFor("没有找到匹配项");
  expect(sent(a, "contains").length).toBeGreaterThan(0);
  expect(sent(a, "load").length).toBe(0);
  expect(sent(a, "export").length).toBe(0);
});
