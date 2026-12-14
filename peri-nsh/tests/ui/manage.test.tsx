import { expect, test, type App, type OpenOptions } from "nsh/test";
import type { Workspace } from "../../src/domain";
import { frame, endpoint, fixture, network, openWeb, sampleSessions, started, storageOf, workspaceKey } from "./helpers";

function launch(options: OpenOptions = {}) {
  return openWeb(options);
}
async function saved(a: App): Promise<Workspace> {
  await a.wait(250);
  return JSON.parse(a.storage()[workspaceKey]);
}
async function manage(a: App) {
  await a.press("管理项目来源");
}
async function writeNote(a: App, title: string, text: string) {
  await a.type("名称", title);
  await a.type("正文", text);
  await a.press("保存来源");
}
async function upload(a: App) {
  await a.press("添加附件");
  await a.press("上传文本文件");
}

test("管理项目来源只保存资料，文件入口才选择附件", async () => {
  const a = await launch();
  await manage(a);
  await a.press("文字");
  await writeNote(a, "评审记录", "不自动加入草稿");
  const w = await saved(a);
  const source = w.sources.find((s) => s.title === "评审记录")!;
  expect(source.project).toBe("super");
  expect(w.drafts["p:super"].sources).toEqual([]);
  await manage(a);
  await a.press("评审记录");
  expect(a.shows("编辑来源")).toBe(true);
  await a.press("关闭");
  await a.press("添加附件");
  await a.press("从资料空间选择");
  await a.press("评审记录");
  await a.press("完成 · 已选 1 项");
  expect((await saved(a)).drafts["p:super"].sources).toEqual([source.id]);
});

test("在管理面板上传也不改草稿，附件入口可直接写入草稿", async () => {
  const a = await launch();
  a.onPick(() => [{ name: "log.txt", data: new TextEncoder().encode("昨日记录") }]);
  await manage(a);
  await a.press("上传");
  const w = await saved(a);
  expect(w.sources[0].title).toBe("log.txt");
  expect(w.drafts["p:super"].sources).toEqual([]);
  await a.press("添加附件");
  await a.press("从资料空间选择");
  await a.press("文字");
  await writeNote(a, "问卷", "调查问题");
  const next = await saved(a);
  expect(next.drafts["p:super"].sources).toEqual([next.sources[0].id]);
});

test("从其他项目复制资料副本，原件和草稿不变，避免重复添加", async () => {
  const w = fixture();
  w.sources.push({ id: "math-note", project: "math", kind: "note", title: "数学笔记", body: "重要摘要" });
  const a = await launch({ storage: storageOf(w) });
  const original = w.sources.find((s) => s.id === "math-note")!;
  await manage(a);
  await a.press("从资料空间选择");
  await a.press("数学笔记");
  const next = await saved(a);
  expect(next.sources[0]).toMatchObject({ project: "super", body: original.body, title: original.title });
  expect(next.sources[0].id).not.toBe(original.id);
  expect(next.sources.some((s) => s.id === original.id && s.project === "math")).toBe(true);
  expect(next.drafts["p:super"].sources).toEqual([]);
  await manage(a);
  await a.press("从资料空间选择");
  await a.press("label:数学笔记 >> nth=0");
  expect(a.shows("项目中已有这份资料")).toBe(true);
  expect((await saved(a)).sources).toHaveLength(w.sources.length + 1);
  await a.press("关闭");
  await a.press("数学笔记");
  await a.press("删除来源");
  await a.press("确认删除这份本地资料");
  const after = await saved(a);
  expect(after.sources.some((s) => s.id === original.id && s.project === "math")).toBe(true);
});

test("修改已引用资料后，现有草稿保持引用，失败恢复不自动带上新版", async () => {
  const a = await launch({
    network: network({
      ["POST " + endpoint + "send"]: { status: 502, body: { error: "暂时不可用" } },
    }),
  });
  await a.press("添加附件");
  await a.press("粘贴文字");
  await writeNote(a, "报告", "第一次报告");
  await a.type("消息", "请核对");
  await a.press("发送");
  await a.waitFor("恢复输入");
  await a.press("资料空间");
  await a.press("label:报告 >> nth=0");
  await a.press("编辑来源");
  await a.type("正文", "第二次报告");
  await a.press("保存来源");
  const w = await saved(a);
  expect(w.sources[0].body).toContain("第二次报告");
  expect(w.sessions["session-a"]).toMatchObject({ project: "super" });
  expect(w.drafts["t:session-a"].sources).toEqual([w.sources[0].id]);
  await a.press("恢复输入");
  await a.press("替换当前草稿");
  expect(a.value("消息")).toBe("请核对");
  expect(a.shows("label:报告")).toBe(false);
});

test("运行期间归档和移动被拒绝时不跳转，停止后能归档和恢复", async () => {
  const a = await launch({
    network: network({
      ["POST " + endpoint + "send"]: { body: started, parts: [{ body: frame({ type: "done", sessionId: "session-a", stopReason: "cancelled", text: "" }), delay: 1200 }] },
    }),
  });
  await a.type("消息", "运行中");
  await a.press("发送");
  await a.waitFor("停止生成");
  await a.press("聊天选项");
  await a.press("归档聊天");
  expect(a.shows("移除本地归属")).toBe(true);
  await a.press("label:SuperAgent >> nth=0");
  expect(a.shows("移动聊天")).toBe(true);
  await a.press("关闭");
  await a.press("停止生成");
  await a.waitFor("已停止");
  await a.press("聊天选项");
  await a.press("归档聊天");
  expect((await saved(a)).sessions["session-a"]).toMatchObject({ project: "super", archived: true });
  const b = await launch({
    storage: a.storage(),
    network: network({
      ["POST " + endpoint + "list"]: {
        body: { sessions: [...sampleSessions, { sessionId: "session-a", title: "运行中" }] },
      },
    }),
  });
  await b.press("更多");
  await b.press("已归档");
  await b.press("label:运行中 >> nth=0");
  expect(b.shows("分享聊天")).toBe(true);
});

// 1x1 PNG. A file picker and pasted files pass through the same importer.
const png = new Uint8Array([
  137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0, 0, 0, 181,
  28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 248, 15, 0, 1, 5, 1, 1, 39, 24, 227, 102, 0, 0,
  0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
]);

test("二进制内容即使伪装成文本也不会进入草稿", async () => {
  const a = await launch();
  a.onPick(() => [{ name: "剪贴板.txt", data: png }]);
  await upload(a);
  expect(a.texts().join(" ")).toContain("当前仅支持 UTF-8 文本");
  expect((await saved(a)).drafts["p:super"].sources).toHaveLength(0);
});

test("图片内容不受支持时报告文件名，批量导入不留下部分记录", async () => {
  const a = await launch();
  a.onPick(() => [
    { name: "good.txt", data: new TextEncoder().encode("正常") },
    { name: "bad.png", type: "image/png", data: new TextEncoder().encode("bad") },
  ]);
  await upload(a);
  expect(a.texts().join(" ")).toContain("bad.png 是图片，当前仅支持 UTF-8 文本");
  await a.press("关闭");
  await a.press("项目来源");
  expect(a.shows("good.txt")).toBe(false);
  expect(a.shows("bad.png")).toBe(false);
});

test("选择九个文件不会静默截断，八个文本文件可一次添加", async () => {
  const a = await launch();
  const file = (i: number) => ({ name: "file" + i + ".txt", data: new TextEncoder().encode("内容 " + i) });
  a.onPick(() => Array.from({ length: 9 }, (_, i) => file(i)));
  await upload(a);
  expect(a.texts().join(" ")).toContain("一次最多选择 8 个文件");
  await a.press("关闭");
  a.onPick(() => Array.from({ length: 8 }, (_, i) => file(i)));
  await upload(a);
  expect((await saved(a)).drafts["p:super"].sources).toHaveLength(8);
});

test("项目标签向辅助技术报告当前选择", async () => {
  const a = await launch();
  expect(a.accessibility("label:最近聊天")?.selected).toBe(true);
  expect(a.accessibility("label:项目来源")?.selected).toBe(false);
  await a.press("项目来源");
  expect(a.accessibility("label:最近聊天")?.selected).toBe(false);
  expect(a.accessibility("label:项目来源")?.selected).toBe(true);
});

test("真实会话列表为无标题会话显示本地日期和会话标识", async () => {
  const w = fixture();
  w.sessions["a-01"] = { project: "super" };
  w.sessions["a-02"] = { project: "super" };
  w.sessions["a-03"] = { project: "super" };
  w.sessions["a-04"] = { project: "super" };
  const a = await launch({
    storage: storageOf(w),
    network: network({
      ["POST " + endpoint + "list"]: {
        body: {
          sessions: [
            { sessionId: "a-01", title: "新会话", updatedAt: "2026-05-23T15:35:00" },
            { sessionId: "a-02", title: "", updatedAt: "无法解析" },
            { sessionId: "a-03", title: "新聊天", updatedAt: "2026-05-23T15:35:00" },
            { sessionId: "a-04", title: "有标题会话", updatedAt: "2026-05-23T15:35:00" },
          ],
        },
      },
    }),
  });
  await a.press("更多");
  await a.press("Peri 会话");
  const labels = a.texts().join(" ");
  expect(labels).toContain("2026年5月23日 15:35 · a-01");
  expect(labels).toContain("a-02");
  expect(labels).toContain("2026年5月23日 15:35 · a-03");
  expect(labels).toContain("有标题会话");
  expect(labels).not.toContain("a-04");
  expect(labels).not.toContain("NaN");
});

test("大文件、批次超额和错误编码均给出针对性提示，已有草稿保持不变", async () => {
  const a = await launch();
  await a.type("消息", "保留这份草稿");
  const MiB = 1024 * 1024;
  a.onPick(() => [{ name: "large.txt", data: new Uint8Array(MiB + 1) }]);
  await upload(a);
  expect(a.texts().join(" ")).toContain("large.txt 超过单文件 1 MiB 限额");
  await a.press("关闭");
  a.onPick(() =>
    Array.from({ length: 3 }, (_, i) => ({ name: i + ".txt", data: new Uint8Array(768 * 1024) })),
  );
  await upload(a);
  expect(a.texts().join(" ")).toContain("合计 2 MiB。请分批添加");
  await a.press("关闭");
  a.onPick(() => [{ name: "bad.txt", data: new Uint8Array([0xff, 0xfe, 0xff]) }]);
  await upload(a);
  expect(a.texts().join(" ")).toContain("bad.txt 无法读取");
  await a.press("关闭");
  const w = await saved(a);
  expect(w.drafts["p:super"].text).toBe("保留这份草稿");
  expect(w.drafts["p:super"].sources).toEqual([]);
  expect(w.sources).toHaveLength(2);
});

test("移除项目后聊天不再显示，资料保留为未分组", async () => {
  const a = await launch();
  await a.type("消息", "项目草稿");
  await a.press("打开 Peri登录对接问题");
  await a.type("消息", "会话草稿");
  await a.press("添加附件");
  await a.press("从资料空间选择");
  await a.press("Native Shell");
  await a.press("完成 · 已选 1 项");
  await a.press("返回项目");
  await a.press("项目选项");
  await a.press("移除项目");
  await a.press("确认移除项目");
  const w = await saved(a);
  const sid = sampleSessions.find((s) => s.title === "Peri登录对接问题")!.sessionId;
  expect(w.drafts["p:super"]).toBe(undefined);
  expect(Object.values(w.sessions).some((s) => s.project === "super")).toBe(false);
  expect(w.sources.some((s) => s.project === "super")).toBe(false);
  expect(w.sessions[sid]).toMatchObject({ project: "" });
  expect(w.sources.find((s) => s.title === "Native Shell")).toMatchObject({ project: "" });
  expect(w.drafts["t:" + sid].sources).toHaveLength(1);
  const b = await launch({ storage: a.storage() });
  expect(b.shows("打开 Peri登录对接问题")).toBe(false);
  await b.press("资料空间");
  expect(b.shows("Native Shell")).toBe(true);
  expect((await saved(b)).sources.find((s) => s.title === "Native Shell")).toMatchObject({ project: "" });
  await b.press("关闭");
  await b.press("更多");
  await b.press("Peri 会话");
  expect(b.shows("Peri登录对接问题")).toBe(false);
  expect(b.shows("未归属")).toBe(false);
});

test("移除本地归属要先确认，只清理归属和草稿", async () => {
  const a = await launch();
  const sid = sampleSessions.find((s) => s.title === "Peri登录对接问题")!.sessionId;
  await a.press("打开 Peri登录对接问题");
  await a.type("消息", "保留到确认");
  await a.press("聊天选项");
  await a.press("移除本地归属");
  await a.press("保留归属");
  await a.press("关闭");
  expect(a.value("消息")).toBe("保留到确认");
  await a.press("聊天选项");
  await a.press("移除本地归属");
  await a.press("确认移除本地归属");
  await a.wait(350);
  const raw = a.storage()[workspaceKey];
  const w = JSON.parse(raw);
  expect(raw).not.toContain("保留到确认");
  expect(w.sessions[sid]).toBe(undefined);
  expect(w.drafts["t:" + sid]).toBe(undefined);
  expect(raw).toContain("Native Shell");
  expect(a.shows("Peri登录对接问题")).toBe(false);
  await a.press("更多");
  await a.press("Peri 会话");
  expect(a.shows("Peri登录对接问题")).toBe(false);
  expect(a.shows("未归属")).toBe(false);
});
