import { expect, test } from "nsh/test";
import {
  done,
  endpoint,
  fixture,
  frame,
  network,
  openWeb,
  started,
  storageOf,
  workspaceKey,
} from "./helpers";

const tool = (value: object) => frame({ type: "tool", ...value });

test("工具事件渲染为可折叠卡片并合并到回复", async () => {
  const a = await openWeb({
    network: network({
      ["POST " + endpoint + "send"]: {
        body:
          started +
          tool({
            phase: "start",
            id: "t1",
            name: "Bash",
            kind: "execute",
            status: "in_progress",
            rawInput: { command: "npm test" },
          }) +
          tool({
            phase: "end",
            id: "t1",
            name: "Bash",
            kind: "execute",
            status: "completed",
            rawInput: { command: "npm test" },
            output: "line1\nline2\nline3\nline4\nline5",
            isError: false,
          }) +
          tool({
            phase: "start",
            id: "t2",
            name: "Write",
            kind: "edit",
            status: "in_progress",
            rawInput: { file_path: "/tmp/a.ts" },
          }) +
          tool({
            phase: "end",
            id: "t2",
            name: "Write",
            kind: "edit",
            status: "failed",
            rawInput: { file_path: "/tmp/a.ts" },
            output: "permission denied",
            isError: true,
            images: 2,
            changes: [{ path: "/tmp/a.ts", added: 2, removed: 1, oldLines: 3, newLines: 4 }],
          }) +
          tool({
            phase: "start",
            id: "t3",
            name: "TodoWrite",
            status: "in_progress",
            rawInput: {
              todos: [
                { content: "检查", status: "completed" },
                { content: "修复", status: "in_progress", activeForm: "修复中" },
              ],
            },
          }) +
          tool({
            phase: "end",
            id: "t3",
            name: "TodoWrite",
            status: "completed",
            output: "updated",
            isError: false,
            todos: [
              { content: "检查", status: "completed" },
              { content: "修复", status: "in_progress", activeForm: "修复中" },
            ],
          }) +
          frame({ type: "delta", text: "完成" }) +
          done("完成"),
      },
    }),
  });
  await a.type("消息", "执行工具");
  await a.press("发送");
  await a.waitFor("复制回复");
  expect(a.shows("工具 Shell · 完成")).toBe(true);
  expect(a.shows("工具 Write · 失败")).toBe(true);
  expect(a.shows("工具 TodoWrite · 完成")).toBe(true);
  expect(a.shows("npm test")).toBe(true);
  expect(a.shows("permission denied")).toBe(true);
  expect(a.shows("/tmp/a.ts")).toBe(true);
  expect(a.shows("+2")).toBe(true);
  expect(a.shows("−1")).toBe(true);
  expect(a.shows("图片 × 2")).toBe(true);
  expect(a.shows("检查")).toBe(true);
  expect(a.shows("修复")).toBe(true);
  await a.press("工具 Shell · 完成");
  expect(a.texts().join(" ")).toContain("line5");
});

test("工具卡片在 done 前即可看到", async () => {
  const a = await openWeb({
    network: network({
      ["POST " + endpoint + "send"]: {
        body:
          started +
          tool({
            phase: "start",
            id: "live",
            name: "Bash",
            kind: "execute",
            status: "in_progress",
            rawInput: { command: "sleep 1" },
          }) +
          tool({
            phase: "end",
            id: "live",
            name: "Bash",
            kind: "execute",
            status: "completed",
            rawInput: { command: "sleep 1" },
            output: "done",
            isError: false,
          }),
        parts: [{ body: done("完成"), delay: 5000 }],
      },
    }),
  });
  await a.type("消息", "执行");
  await a.press("发送");
  await a.waitFor("工具 Shell · 完成");
  expect(a.shows("停止生成")).toBe(true);
  await a.press("停止生成");
});

test("历史工具条目可回放，本地旧消息不再显示", async () => {
  const history = {
    messages: [
      { role: "user", text: "请求" },
      {
        role: "assistant",
        text: "答案",
        tools: [
          {
            id: "call-1",
            name: "Read",
            title: "Read",
            kind: "read",
            status: "completed",
            rawInput: { file_path: "/tmp/a.rs" },
            inputTruncated: false,
            output: "file body",
            outputTruncated: false,
            isError: false,
            images: 0,
          },
        ],
      },
    ],
  };
  const w = fixture();
  w.sessions["old"] = { project: "super" };
  const a = await openWeb({
    storage: storageOf(w),
    network: network({
      ["POST " + endpoint + "list"]: { body: { sessions: [{ sessionId: "old", title: "旧会话" }] } },
      ["POST " + endpoint + "load"]: { body: history },
    }),
  });
  await a.press("更多");
  await a.press("Peri 会话");
  await a.press("label:旧会话 >> nth=0");
  await a.waitFor("file body");
  expect(a.shows("工具 Read · 完成")).toBe(true);
  expect(a.shows("/tmp/a.rs")).toBe(true);

  const legacy = {
    version: 1,
    project: "super",
    threads: [
      {
        id: "legacy",
        project: "super",
        title: "旧标题",
        updated: 1,
        sessionId: "legacy-session",
        messages: [
          { role: "user", text: "旧问题" },
          { role: "assistant", text: "旧回答" },
        ],
      },
    ],
    projects: [{ id: "super", title: "SuperAgent", instructions: "" }],
    sources: [],
    drafts: {},
    profile: "Ki",
  };
  const b = await openWeb({
    storage: { [workspaceKey]: JSON.stringify(legacy) },
    network: network({
      ["POST " + endpoint + "list"]: { body: { sessions: [{ sessionId: "legacy-session", title: "旧会话" }] } },
      ["POST " + endpoint + "load"]: { body: { messages: [{ role: "assistant", text: "来自 Peri 的回答" }] } },
    }),
  });
  await b.press("打开 旧会话");
  await b.waitFor("来自 Peri 的回答");
  expect(b.shows("旧回答")).toBe(false);
  const saved = JSON.parse(b.storage()[workspaceKey]);
  expect(saved.version).toBe(2);
  expect(saved.threads).toBe(undefined);
  expect(JSON.stringify(saved)).not.toContain("旧回答");
});

test("已连接工作区常驻显示 Bypass 标记", async () => {
  const a = await openWeb();
  expect(a.shows("Bypass")).toBe(true);
  await a.press("打开 Peri登录对接问题");
  expect(a.shows("Bypass")).toBe(true);
});
