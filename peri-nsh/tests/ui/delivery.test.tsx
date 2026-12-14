import { expect, test } from "nsh/test";
import { answer, done, endpoint, frame, network, openWeb, payload, sent, started, workspaceKey } from "./helpers";

const key = "POST " + endpoint;
const lost = frame({ type: "error", error: "未收到确认" });

test("发送回执丢失后恢复输入，用原键重试且仅展示一份结果", async () => {
  let attempts = 0;
  const a = await openWeb({ network: network({
    [key + "send"]: () => !attempts++ ? { body: lost } : {
      body: frame({ type: "session", sessionId: "session-a", existing: true }) + done("执行成功"),
    },
    [key + "load"]: { body: { sessionId: "session-a", status: "idle", messages: [
      { role: "user", text: "只执行一次" }, { role: "assistant", text: "执行成功" },
    ] } },
  }) });
  await a.type("消息", "只执行一次");
  await a.press("发送");
  await a.waitFor("恢复输入");
  const original = payload(a, "send");
  await a.press("恢复输入");
  await a.press("发送");
  await a.waitUntil(() => sent(a, "load").length === 2);
  await a.waitFor("执行成功");
  expect(sent(a, "send")).toHaveLength(2);
  expect(payload(a, "send")).toEqual(original);
  expect(a.texts().filter((text) => text === "执行成功")).toHaveLength(1);
});

test("离线失败草稿重开后保留同一请求，不另存附件正文", async () => {
  const a = await openWeb({ network: network({ [key + "send"]: { body: lost } }) });
  await a.type("消息", "原始问题");
  await a.press("添加附件");
  await a.press("从资料空间选择");
  await a.press("Native Shell");
  await a.press("完成 · 已选 1 项");
  await a.press("发送");
  await a.waitFor("恢复输入");
  await a.wait(350);
  const storage = a.storage();
  const retry = JSON.parse(storage[workspaceKey]).drafts["t:session-a"];
  expect(retry.unconfirmed.turnId).toBe(payload(a, "send").turnId);
  expect(JSON.stringify(retry)).not.toContain("https://nsh.dev/");
  const b = await openWeb({ storage, network: network({
    [key + "list"]: { body: { sessions: [{ sessionId: "session-a", title: "历史会话" }] } },
  }) });
  await b.press("打开 历史会话");
  await b.waitUntil(() => b.value("消息") === "原始问题");
  await b.press("发送");
  await b.waitFor("第一段内容");
  expect(payload(b, "send")).toEqual(payload(a, "send"));
});

for (const reason of ["edited", "INPUT_REJECTED", "TURN_FAILED"]) {
  test("内容变化或明确失败时发起新提交 · " + reason, async () => {
    let calls = 0;
    const failure = reason === "edited" ? lost : frame({ type: "error", error: "未成功", code: reason });
    const a = await openWeb({ network: network({
      [key + "send"]: () => !calls++ ? { body: failure } : answer,
    }) });
    await a.type("消息", "请发送");
    await a.press("发送");
    await a.waitFor("恢复输入");
    const original = payload(a, "send");
    if (reason === "edited") await a.type("消息", "新内容");
    await a.press("发送");
    await a.waitFor("第一段内容");
    expect(payload(a, "send").turnId).not.toBe(original.turnId);
  });
}

test("取消创建后草稿未变则复用创建标识，标题过滤控制字符且正文保持不变", async () => {
  let attempts = 0;
  const a = await openWeb({ network: network({
    [key + "prepare"]: () => ({ body: { sessionId: "session-a" }, delay: !attempts++ ? 5000 : 0 }),
  }) });
  await a.type("消息", "x\u0001y");
  await a.press("发送");
  await a.waitUntil(() => sent(a, "prepare").length === 1);
  await a.press("取消发送");
  await a.waitFor("发送");
  await a.press("发送");
  await a.waitFor("第一段内容");
  const ids = sent(a, "prepare").map((r) =>
    Object.entries(r.headers).find(([name]) => name.toLowerCase() === "idempotency-key")?.[1]);
  expect(ids).toHaveLength(2);
  expect(!!ids[0]).toBe(true);
  expect(ids[1]).toBe(ids[0]);
  expect(payload(a, "prepare").title).toBe("xy");
  expect(payload(a, "send").text).toBe("x\u0001y");
});

test("取消等待历史立即释放编辑器，原有历史仍能完成", async () => {
  const a = await openWeb({ network: network({
    [key + "load"]: { delay: 5000, body: {
      sessionId: "example-2", status: "idle", messages: [{ role: "user", text: "共享历史" }],
    } },
  }) });
  await a.press("打开 Peri登录对接问题");
  await a.type("消息", "暂不发送");
  await a.press("发送");
  await a.waitFor("取消发送");
  await a.press("取消发送");
  await a.waitFor("发送", { timeout: 500 });
  expect(a.value("消息")).toBe("暂不发送");
  await a.wait(5100);
  expect(a.shows("共享历史")).toBe(true);
  expect(sent(a, "load")).toHaveLength(1);
  expect(sent(a, "prepare")).toHaveLength(0);
  expect(sent(a, "send")).toHaveLength(0);
});

test("停止请求被拒绝时仍接收正常结束帧", async () => {
  const a = await openWeb({ network: network({
    [key + "send"]: { body: started, parts: [{ body: done("正常结束"), delay: 1800 }] },
    [key + "cancel"]: { status: 409, body: { error: "回合已经结束" } },
  }) });
  await a.type("消息", "保持订阅");
  await a.press("发送");
  await a.waitFor("停止生成");
  await a.press("停止生成");
  await a.wait(1900);
  expect(a.shows("正常结束")).toBe(true);
  expect(a.shows("恢复输入")).toBe(false);
  expect(sent(a, "cancel")).toHaveLength(1);
});

test("dot 正在打开时不会向上一会话发起准备请求", async () => {
  const a = await openWeb({ network: network({
    [key + "dot"]: { delay: 2400, body: { sessionId: "dot-first" } },
  }) });
  await a.type("消息", "原始草稿");
  await a.press("dot");
  await a.waitUntil(() => sent(a, "dot").length === 1);
  await a.keyboard.press("mod+enter");
  await a.wait(2600);
  expect(sent(a, "prepare")).toHaveLength(0);
  expect(sent(a, "send")).toHaveLength(0);
  expect(payload(a, "load").sessionId).toBe("dot-first");
});
