import { expect, test } from "nsh/test";
import { done, endpoint, fixture, frame, network, openWeb, payload, sent, started, storageOf, workspaceKey } from "./helpers";

const key = "POST " + endpoint;
const question = frame({
  type: "question",
  requestId: "ask-now",
  title: "请选择验证范围",
  questions: [
    {
      id: "ask_user_question_0", title: "环境", multiple: false,
      options: [{ value: "local", label: "本地" }, { value: "remote", label: "远端" }],
    },
    {
      id: "ask_user_question_1", title: "检查项", multiple: true,
      options: [{ value: "test", label: "测试" }, { value: "type", label: "类型" }],
    },
    { id: "ask_user_question_2", title: "补充建议", multiple: false, options: [] },
  ],
});
const turnId = "turn_input_6b6678fb-6162-4486-af6d-b20514e88fe7";
const sessionId = "session-a";

test("恢复待答复回合，单选、多选和文本一起交回 Mini，不重复发送", async () => {
  const w = fixture();
  w.sessions[sessionId] = { project: "super" };
  w.drafts["t:" + sessionId] = { text: "下一轮草稿", sources: [] };
  const a = await openWeb({
    storage: storageOf(w),
    network: network({
      [key + "list"]: { body: { sessions: [{ sessionId, title: "待答复聊天" }] } },
      [key + "load"]: { body: {
        sessionId, status: "requires_action", turnId, model: "actual-model",
        messages: [{ role: "user", text: "开始验证" }],
      } },
      [key + "resume"]: {
        body: started + question,
        parts: [{ body: done("验证结束").trimEnd(), delay: 1800 }],
      },
    }),
  });
  await a.press("打开 待答复聊天");
  await a.waitFor("提交回答");
  expect(payload(a, "resume")).toEqual({ sessionId, turnId });
  expect(sent(a, "send")).toHaveLength(0);
  expect(sent(a, "prepare")).toHaveLength(0);
  expect(sent(a, "answer")).toHaveLength(0);
  await a.press("远端");
  await a.press("本地");
  await a.press("测试");
  await a.press("类型");
  await a.type("补充建议", "输出覆盖率");
  await a.press("提交回答");
  await a.waitUntil(() => sent(a, "answer").length > 0);
  expect(payload(a, "answer")).toEqual({
    turnId, action: "accept", requestId: "ask-now",
    content: { ask_user_question_0: "local", ask_user_question_1: ["test", "type"], ask_user_question_2: "输出覆盖率" },
  });
  expect(sent(a, "permission")).toHaveLength(0);
  await a.waitFor("验证结束");
  expect(a.count("开始验证")).toBe(1);
  expect(a.value("消息")).toBe("下一轮草稿");
  await a.press("会话模型");
  expect(a.texts().join(" ")).toContain("actual-model");
  expect(a.shows("模型 ID")).toBe(false);
  expect(a.storage()[workspaceKey]).not.toContain("输出覆盖率");
});

for (const action of ["decline", "cancel"]) {
  test("未回答的问题不传递选项 · " + action, async () => {
    const a = await openWeb({
      network: network({
        [key + "send"]: { body: started + question, parts: [{ body: done("结束"), delay: 1500 }] },
      }),
    });
    await a.type("消息", "选择");
    await a.press("发送");
    await a.waitFor("提交回答");
    await a.press("远端");
    if (action === "decline") await a.press("跳过问题");
    else await a.keyboard.press("escape");
    await a.waitUntil(() => sent(a, "answer").length > 0);
    expect(payload(a, "answer")).toEqual({ turnId: payload(a, "send").turnId, requestId: "ask-now", action });
    expect(sent(a, "permission")).toHaveLength(0);
  });
}

test("切换聊天期间可以查阅其他历史，返回运行中的聊天才能回答原问题", async () => {
  const a = await openWeb({
    network: network({
      [key + "send"]: {
        body: started,
        parts: [
          { body: frame({ type: "delta", text: "第一会话专属" }) + question, delay: 900 },
          { body: done("第一会话完成"), delay: 1800 },
        ],
      },
    }),
  });
  await a.type("消息", "第一会话");
  await a.press("发送");
  await a.waitFor("停止生成");
  await a.press("label:Peri登录对接问题 >> nth=0");
  await a.waitFor("继续任务吧");
  await a.wait(1100);
  expect(a.shows("提交回答")).toBe(false);
  expect(a.texts().join(" ")).not.toContain("第一会话专属");
  await a.type("消息", "独立草稿");
  await a.press("返回运行中的聊天");
  await a.waitFor("提交回答");
  expect(sent(a, "load")).toHaveLength(1);
  await a.press("跳过问题");
  await a.waitFor("第一会话完成");
  expect(payload(a, "answer").turnId).toBe(payload(a, "send").turnId);
  await a.press("label:Peri登录对接问题 >> nth=0");
  await a.waitFor("继续任务吧");
  expect(a.value("消息")).toBe("独立草稿");
  expect(a.shows("第一会话完成")).toBe(false);
});

test("仅当前会话的确认帧能开启交互与消息投递", async () => {
  const a = await openWeb({
    network: network({
      [key + "send"]: { body: frame({ type: "session", sessionId: "foreign" }) + question + done("越界") },
    }),
  });
  await a.type("消息", "原会话内容");
  await a.press("发送");
  await a.waitFor("恢复输入");
  expect(a.shows("提交回答")).toBe(false);
  expect(a.shows("越界")).toBe(false);
  expect(a.storage()[workspaceKey]).not.toContain("foreign");
  expect(a.value("消息")).toBe("原会话内容");
});

test("错误会话的历史及未决回合不能覆盖当前聊天", async () => {
  const a = await openWeb({
    network: network({
      [key + "load"]: { body: {
        sessionId: "foreign", turnId, status: "in_progress", messages: [{ role: "user", text: "越界历史" }],
      } },
    }),
  });
  await a.press("打开 Peri登录对接问题");
  await a.waitFor("重试读取历史");
  expect(a.shows("越界历史")).toBe(false);
  expect(sent(a, "resume")).toHaveLength(0);
});

test("确认帧之前请求停止会等待对应回合可控", async () => {
  const a = await openWeb({
    network: network({
      [key + "send"]: { body: " ", parts: [
        { body: started, delay: 500 },
        { body: frame({ type: "done", sessionId, stopReason: "cancelled", text: "" }), delay: 500 },
      ] },
    }),
  });
  await a.type("消息", "延迟提交");
  await a.press("发送");
  await a.waitFor("停止生成");
  await a.press("停止生成");
  expect(sent(a, "cancel")).toHaveLength(0);
  await a.waitFor("已停止");
  expect(sent(a, "cancel")).toHaveLength(1);
  expect(payload(a, "cancel")).toEqual({ turnId: payload(a, "send").turnId });
});

test("思考、计划和上下文用量从流送到回复，重连后忽略重复思考片段", async () => {
  const a = await openWeb({
    network: network({
      [key + "send"]: {
        body: started + frame({ type: "thought", text: "梳理" }) + frame({ type: "thought", text: "日志" }) +
          frame({ type: "plan", entries: [{ status: "completed", content: "核对构建结果" }] }) +
          frame({ type: "usage", used: 50, size: 200 }),
        parts: [{ body: frame({ type: "thought", text: "梳理日志完毕", replace: true }) + done("处理完毕"), delay: 1300 }],
      },
    }),
  });
  await a.type("消息", "检查输出");
  await a.press("发送");
  await a.waitFor("梳理日志");
  expect(a.shows("核对构建结果")).toBe(true);
  await a.waitFor("处理完毕");
  expect(a.texts().join(" ")).toContain("上下文 50 / 200 · 25%");
  await a.press("查看思考");
  expect(a.shows("梳理日志完毕")).toBe(true);
  expect(a.storage()[workspaceKey]).not.toContain("梳理日志");
  expect(a.storage()[workspaceKey]).not.toContain("核对构建结果");
});

test("会话工具面板按已打开会话读取，失败后可以重试", async () => {
  let count = 0;
  const a = await openWeb({
    network: network({
      [key + "tools"]: () => count++ === 0
        ? { status: 503, body: { error: "工具列表暂不可用" } }
        : { body: { tools: [{ name: "Read", kind: "called" }, { name: "docs", kind: "mcp" }] } },
    }),
  });
  await a.press("打开 Peri登录对接问题");
  await a.waitFor("继续任务吧");
  await a.press("会话工具");
  await a.waitFor("重试");
  await a.press("重试");
  await a.waitFor("Read");
  expect(a.shows("docs")).toBe(true);
  expect(payload(a, "tools")).toEqual({ sessionId: "example-2" });
  expect(sent(a, "prepare")).toHaveLength(0);
});

test("会话待发一次性续发原文和附件，保留运行中新输入", async () => {
  let calls = 0;
  const a = await openWeb({
    network: network({
      [key + "send"]: () => ++calls === 1
        ? { body: started, parts: [{ body: done("第一轮完成"), delay: 1800 }] }
        : { body: started + done("第二轮完成") },
    }),
  });
  await a.type("消息", "第一轮");
  await a.press("发送");
  await a.waitFor("停止生成");
  await a.type("消息", "带资料继续");
  await a.press("添加附件");
  await a.press("从资料空间选择");
  await a.press("Native Shell");
  await a.press("完成 · 已选 1 项");
  await a.press("加入队列");
  expect(a.value("消息")).toBe("");
  await a.type("消息", "另一个草稿");
  await a.wait(300);
  expect(JSON.parse(a.storage()[workspaceKey]).queued["t:session-a"]).toEqual({
    text: "带资料继续", sources: ["nsh"],
  });
  await a.waitFor("第二轮完成");
  await a.wait(300);
  expect(sent(a, "send")).toHaveLength(2);
  expect(payload(a, "send").sessionId).toBe(sessionId);
  expect(payload(a, "send").text).toContain("带资料继续");
  expect(payload(a, "send").text).toContain("https://nsh.dev/");
  expect(a.value("消息")).toBe("另一个草稿");
  expect(a.storage()[workspaceKey]).not.toContain("带资料继续");
});

for (const reason of ["switch", "cancelled", "failed", "background", "dialog"]) {
  test("原会话未满足续发条件时仅保留本地待发 · " + reason, async () => {
    const terminal = reason === "failed" ? frame({ type: "error", error: "服务异常" })
      : reason === "cancelled" ? frame({ type: "done", sessionId, stopReason: "cancelled", text: "" })
      : done("第一轮结束");
    const a = await openWeb({
      network: network({
        [key + "send"]: { body: started, parts: [{ body: terminal, delay: 1400 }] },
      }),
    });
    await a.type("消息", "第一轮");
    await a.press("发送");
    await a.waitFor("停止生成");
    await a.type("消息", "仅待发原文");
    await a.press("加入队列");
    if (reason === "switch") {
      await a.press("label:Peri登录对接问题 >> nth=0");
      await a.waitFor("继续任务吧");
      expect(a.shows("取回待发")).toBe(false);
      await a.press("返回运行中的聊天");
    }
    if (reason === "cancelled") await a.press("停止生成");
    if (reason === "background") await a.setLifecycle("background");
    if (reason === "dialog") await a.press("聊天选项");
    await a.wait(2000);
    if (reason === "background") await a.setLifecycle("active");
    if (reason === "dialog") await a.press("关闭");
    expect(sent(a, "send")).toHaveLength(1);
    expect(a.shows("取回待发")).toBe(true);
    const b = await openWeb({
      storage: a.storage(),
      network: network({ [key + "list"]: { body: { sessions: [{ sessionId, title: "第一轮" }] } } }),
    });
    await b.press("打开 第一轮");
    await b.waitFor("取回待发");
    if (b.value("消息")) await b.clear("消息");
    await b.press("取回待发");
    expect(b.value("消息")).toBe("仅待发原文");
    expect(sent(b, "send")).toHaveLength(0);
  });
}

test("选项以外的回答可以替代单选，也可以作为多选的补充", async () => {
  const a = await openWeb({
    network: network({
      [key + "send"]: { body: started + question, parts: [{ body: done("结束"), delay: 2000 }] },
    }),
  });
  await a.type("消息", "选择");
  await a.press("发送");
  await a.waitFor("提交回答");
  await a.press("本地");
  await a.press("自行填写 环境");
  await a.type("自定义回答 · 环境", "预发布");
  await a.press("测试");
  await a.press("自行填写 检查项");
  await a.type("自定义回答 · 检查项", "回滚");
  await a.type("补充建议", "验证数据");
  await a.press("提交回答");
  await a.waitUntil(() => sent(a, "answer").length > 0);
  expect(payload(a, "answer").content).toEqual({
    ask_user_question_0: "预发布",
    ask_user_question_1: ["test", "回滚"],
    ask_user_question_2: "验证数据",
  });
});
