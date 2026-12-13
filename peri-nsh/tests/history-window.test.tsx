import { expect, test } from "nsh/test";
import { endpoint, frame, network, openWeb, payload, sent } from "./helpers";

const route = "POST " + endpoint;
const sessionId = "example-2";
const title = "Peri登录对接问题";
const tail = { turnId: "turn_input_saved", role: "assistant", text: "末条记录" };
const page = { sessionId, status: "idle", older: "previous", messages: [tail] };

test("工作台搜索跳转后的慢历史响应不覆盖新关键词", async () => {
  const a = await openWeb({ network: network({
    [route + "load"]: { delay: 2200, body: page },
    [route + "contains"]: r => {
      const id = JSON.parse(r.body ?? "{}").sessionId;
      return { body: { sessionId: id, matched: id === sessionId } };
    },
    [route + "search"]: r => {
      const query = JSON.parse(r.body ?? "{}").query;
      return { body: { sessionId, total: 1, index: 0, focus: 0, messages: [{ role: "user", text: query + "的结果" }] } };
    },
  }) });
  await a.press("收起侧栏");
  await a.keyboard.press("mod+k");
  await a.type("搜索内容", "初始");
  await a.press("搜索未打开的聊天正文");
  await a.waitFor("聊天正文中有匹配");
  await a.press(title);
  await a.waitFor("查找聊天内容");
  expect(a.value("查找聊天内容")).toBe("初始");
  await a.clear("查找聊天内容");
  await a.type("查找聊天内容", "后来");
  await a.waitFor("后来的结果");
  await a.wait(2300);
  expect(a.value("查找聊天内容")).toBe("后来");
  expect(a.shows("后来的结果")).toBe(true);
  expect(payload(a, "search").query).toBe("后来");
});

test("部分正文搜索失败，展示原因并只重试失败的聊天", async () => {
  let attempts = 0;
  const a = await openWeb({ network: network({
    [route + "contains"]: r => {
      const id = JSON.parse(r.body ?? "{}").sessionId;
      if (id === sessionId && attempts++ === 0) return { status: 503, body: { error: "索引暂时不可用" } };
      return { body: { sessionId: id, matched: id === "example-1" } };
    },
  }) });
  await a.keyboard.press("mod+k");
  await a.type("搜索内容", "较早记录");
  await a.press("搜索未打开的聊天正文");
  await a.waitFor("重试搜索");
  expect(a.shows("聊天正文中有匹配")).toBe(true);
  expect(a.texts().join(" ")).toContain(title + " · 索引暂时不可用");
  const before = sent(a, "contains").length;
  await a.press("重试搜索");
  await a.wait(150);
  expect(sent(a, "contains")).toHaveLength(before + 1);
  expect(payload(a, "contains").sessionId).toBe(sessionId);
  expect(a.shows("重试搜索")).toBe(false);
  expect(a.shows("聊天正文中有匹配")).toBe(true);
});

for (const accepted of [false, true]) {
  test("分页导出保留未同步的失败且不重复已接收的消息 · " + accepted, async () => {
    let turnId = "";
    const a = await openWeb({ network: network({
      [route + "load"]: { body: page },
      [route + "send"]: r => {
        turnId = "turn_input_" + JSON.parse(r.body ?? "{}").turnId;
        return { body: frame({ type: "error", error: "本地连接断开" }) };
      },
      [route + "export"]: () => ({ body: { sessionId, messages: [
        { role: "user", text: "第一条" }, tail, ...(accepted ? [{ turnId, role: "user", text: "尝试发送" }] : []),
      ] } }),
    }) });
    await a.press("打开 " + title);
    await a.waitFor(tail.text);
    await a.type("消息", "尝试发送");
    await a.press("发送");
    await a.waitFor("恢复输入");
    await a.press("分享聊天");
    await a.waitFor("复制 Markdown");
    await a.press("复制 Markdown");
    expect(a.clipboard()).toContain("第一条");
    expect(a.clipboard()?.split("尝试发送")).toHaveLength(2);
    expect(a.clipboard()).toContain("本地连接断开");
  });
}

test("向前翻到尾页按共同回合衔接流式回复，收尾时不重复消息", async () => {
  let turnId = "";
  const a = await openWeb({ network: network({
    [route + "load"]: r => {
      if (!JSON.parse(r.body ?? "{}").cursor) return { body: page };
      return { body: { sessionId, status: "in_progress", turnId, older: "previous", messages: [
        tail, { turnId, role: "user", text: "新请求" },
      ] } };
    },
    [route + "send"]: r => {
      turnId = "turn_input_" + JSON.parse(r.body ?? "{}").turnId;
      return {
        body: frame({ type: "session", sessionId }) + frame({ type: "delta", text: "正在流式回复" }),
        parts: [{ body: frame({ type: "done", sessionId, stopReason: "end_turn", text: "已完成回复" }), delay: 3000 }],
      };
    },
    [route + "search"]: { body: {
      sessionId, total: 1, index: 0, focus: 0, newer: "next", messages: [{ role: "user", text: "旧消息" }],
    } },
  }) });
  await a.press("打开 " + title);
  await a.waitFor(tail.text);
  await a.type("消息", "新请求");
  await a.press("发送");
  await a.waitUntil(() => a.texts().join("").includes("正在流式回复"));
  await a.keyboard.press("mod+f");
  await a.type("查找聊天内容", "旧");
  await a.waitFor("旧消息");
  await a.wait(100);
  await a.press("加载较新消息");
  await a.waitUntil(() => a.texts().join("").includes("正在流式回复"));
  expect(a.count("新请求")).toBe(1);
  expect(a.count(tail.text)).toBe(1);
  expect(a.shows("旧消息")).toBe(true);
  expect(a.shows("加载较新消息")).toBe(false);
  await a.wait(3200);
  expect(a.count("已完成回复")).toBe(1);
  expect(a.count("新请求")).toBe(1);
});

test("可见行跨越三个短页，手动翻页保留相邻可见行的位置", async () => {
  const a = await openWeb({ height: 1050, network: network({
    [route + "load"]: r => {
      const cursor = JSON.parse(r.body ?? "{}").cursor;
      if (!cursor) return { body: page };
      const id = Number(cursor);
      return { body: { sessionId, older: String(id - 1), newer: String(id + 1),
        messages: [{ role: "user", text: "第 " + id + " 页" }] } };
    },
    [route + "search"]: { body: {
      sessionId, total: 1, index: 0, focus: 0, older: "0", newer: "2",
      messages: [{ role: "user", text: "第 1 页" }],
    } },
  }) });
  await a.press("打开 " + title);
  await a.waitFor(tail.text);
  await a.keyboard.press("mod+f");
  await a.type("查找聊天内容", "第");
  await a.waitFor("第 1 页");
  for (const id of [2, 3, 4]) {
    await a.wait(100);
    const top = a.layout("text:第 2 页")?.y;
    await a.press("加载较新消息");
    await a.waitFor("第 " + id + " 页");
    if (id === 4) {
      await a.wait(120);
      expect(a.shows("第 1 页")).toBe(false);
      expect(a.layout("text:第 2 页")?.y).toBe(top);
    }
  }
});
