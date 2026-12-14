import { expect, test } from "nsh/test";
import { done, endpoint, frame, network, openWeb, payload, sent, started } from "./helpers";

test("键盘命令打开本机帮助，保留非命令草稿，路径按原文发送", async () => {
  const a = await openWeb();
  await a.type("消息", "/help");
  await a.submit("消息");
  expect(a.shows("快捷键与帮助")).toBe(true);
  await a.keyboard.press("escape");
  expect(a.value("消息")).toBe("");
  expect(sent(a, "send")).toHaveLength(0);
  await a.type("消息", "/src/main.rs");
  await a.press("会话命令");
  await a.keyboard.press("escape");
  expect(a.value("消息")).toBe("/src/main.rs");
  await a.submit("消息");
  await a.waitFor("复制回复");
  expect(payload(a, "send").text).toContain("/src/main.rs");
  await a.type("消息", "/tools");
  await a.submit("消息");
  expect(a.shows("会话工具")).toBe(true);
  expect(sent(a, "send")).toHaveLength(1);
});

test("引用资料补全只替换末尾词，允许撤回并保留正文", async () => {
  const a = await openWeb();
  await a.type("消息", "请总结 @Native");
  await a.submit("消息");
  expect(a.value("消息")).toBe("请总结 ");
  expect(a.shows("Native Shell")).toBe(true);
  await a.press("Native Shell");
  await a.submit("消息");
  await a.waitFor("复制回复");
  expect(payload(a, "send").text).not.toContain("https://nsh.dev");
});

test("输入历史遵守上下键切换，编辑后不覆盖草稿", async () => {
  const a = await openWeb();
  await a.type("消息", "第一条输入");
  await a.submit("消息");
  await a.waitFor("复制回复");
  await a.type("消息", "a");
  await a.clear("消息");
  await a.keyboard.press("ArrowUp");
  expect(a.value("消息")).toBe("第一条输入");
  await a.keyboard.press("ArrowDown");
  expect(a.value("消息")).toBe("");
  await a.type("消息", "编辑中");
  await a.keyboard.press("ArrowUp");
  expect(a.value("消息")).toBe("编辑中");
});

test("流式思考、待办、用量及代码块在回复收尾后仍可核对", async () => {
  const text = "检查完毕\n\n\x60\x60\x60ts\nconst answer = 42;\n\x60\x60\x60";
  const a = await openWeb({
    network: network({
      ["POST " + endpoint + "send"]: {
        body: started + frame({ type: "thought", text: "核对测试结果" }) +
          frame({ type: "plan", entries: [{ content: "执行编译检查", status: "in_progress" }] }) +
          frame({ type: "usage", used: 2048, size: 4096 }),
        parts: [{ body: frame({ type: "delta", text }) + done(text), delay: 2600 }],
      },
    }),
  });
  await a.type("消息", "编译项目");
  await a.submit("消息");
  await a.waitFor("正在思考");
  expect(a.shows("核对测试结果")).toBe(true);
  expect(a.shows("执行编译检查")).toBe(true);
  expect(a.texts().join(" ")).toContain("50%");
  await a.wait(2700);
  await a.press("查看思考");
  expect(a.shows("核对测试结果")).toBe(true);
  expect(a.shows("执行编译检查")).toBe(true);
  await a.press("复制代码");
  expect(a.clipboard()).toContain("const answer = 42;");
  await a.press("复制回复");
  expect(a.clipboard()).toBe(text);
});

test("当前聊天查找可定位尚未挂载的早期历史", async () => {
  const messages = Array.from({ length: 100 }, (_, i) => ({
    role: i % 2 ? "assistant" : "user", text: "构建任务 " + (i + 1),
  }));
  const a = await openWeb({
    network: network({
      ["POST " + endpoint + "load"]: { body: {
        sessionId: "example-5", status: "idle", messages: messages.slice(-40), older: "before-61",
      } },
      ["POST " + endpoint + "search"]: { body: {
        sessionId: "example-5", status: "idle", messages: messages.slice(0, 40), newer: "after-40",
        index: 0, total: 1, focus: 24,
      } },
    }),
  });
  await a.press("打开 架构审查报告");
  await a.waitFor("构建任务 100");
  expect(a.shows("text:构建任务 25")).toBe(false);
  await a.keyboard.press("mod+f");
  await a.type("查找聊天内容", "任务 25");
  await a.wait(250);
  expect(payload(a, "search")).toEqual({ sessionId: "example-5", query: "任务 25", index: 0 });
  expect(a.layout("text:构建任务 25")?.clipped).toBe(false);
  await a.keyboard.press("escape");
  expect(a.shows("查找聊天内容")).toBe(false);
  await a.press("回到底部");
  await a.wait(100);
  expect(a.layout("text:构建任务 100")?.clipped).toBe(false);
});

test("生成时回车保留草稿，显式排队后取回不会覆盖后续编辑", async () => {
  const a = await openWeb({
    network: network({
      ["POST " + endpoint + "send"]: {
        body: started,
        parts: [{ body: done("已完成"), delay: 6000 }],
      },
    }),
  });
  await a.type("消息", "运行中的任务");
  await a.submit("消息");
  await a.waitFor("停止生成");
  await a.type("消息", "后续待办");
  await a.submit("消息");
  expect(a.value("消息")).toBe("后续待办");
  expect(a.shows("取回待发")).toBe(false);
  expect(a.shows("停止生成")).toBe(true);
  await a.press("加入队列");
  expect(a.shows("本轮完成后发送")).toBe(true);
  expect(a.value("消息")).toBe("");
  expect(a.shows("text:后续待办")).toBe(true);
  await a.type("消息", "全新的草稿");
  await a.press("取回待发");
  expect(a.value("消息")).toBe("全新的草稿");
  expect(a.shows("text:后续待办")).toBe(true);
  await a.clear("消息");
  await a.press("取回待发");
  expect(a.value("消息")).toBe("后续待办");
  expect(a.shows("取回待发")).toBe(false);
  await a.wait(6100);
  expect(sent(a, "send")).toHaveLength(1);
});

test("中止回复保留待发预览，显式取消待发不影响新稿", async () => {
  const a = await openWeb({
    width: 390, height: 844,
    network: network({
      ["POST " + endpoint + "send"]: {
        body: started,
        parts: [{ body: frame({ type: "done", sessionId: "session-a", stopReason: "cancelled", text: "" }), delay: 1800 }],
      },
    }),
  });
  await a.type("消息", "第一轮");
  await a.submit("消息");
  await a.waitFor("停止生成");
  await a.type("消息", "追加任务");
  await a.press("加入队列");
  await a.press("停止生成");
  await a.wait(1900);
  expect(sent(a, "send")).toHaveLength(1);
  expect(a.shows("待发 · 取回后发送")).toBe(true);
  expect(a.shows("text:追加任务")).toBe(true);
  await a.type("消息", "新稿");
  await a.press("取消待发");
  expect(a.shows("取回待发")).toBe(false);
  expect(a.value("消息")).toBe("新稿");
});
