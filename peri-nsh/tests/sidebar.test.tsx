import { expect, test, type App } from "nsh/test";
import { endpoint, fixture, network, openWeb, storageOf, workspaceKey } from "./helpers";

function setup() {
  const workspace = fixture();
  workspace.projects = [
    { id: "super", title: "研发", instructions: "" },
    { id: "design", title: "产品", instructions: "" },
    { id: "empty", title: "空项目", instructions: "" },
  ];
  workspace.sessions = {
    spec: { project: "super" },
    log: { project: "super" },
    ops: { project: "design" },
  };
  const sessions = [
    { sessionId: "spec", title: "需求记录", updatedAt: "2026-01-09T10:00:00Z" },
    { sessionId: "log", title: "版本日志", updatedAt: "2026-01-08T10:00:00Z" },
    { sessionId: "ops", title: "上线准备", updatedAt: "2026-01-07T10:00:00Z" },
  ];
  return { storage: storageOf(workspace), network: network({ ["POST " + endpoint + "list"]: { body: { sessions } } }) };
}

function bounds(a: App, name: string) {
  const box = a.layout("label:" + name + " >> nth=0");
  if (!box) throw Error("未显示 " + name);
  return box;
}

function dy(a: App, from: string, to: string) {
  const center = (name: string) => {
    const box = bounds(a, name);
    return box.y + box.height / 2;
  };
  return center(to) - center(from);
}

test("拖动会话显示插入位置，放下后保存顺序并允许移到空项目", async () => {
  const config = setup();
  const a = await openWeb(config);
  await a.dragAndHold("label:版本日志", { y: dy(a, "版本日志", "需求记录") - 8 });
  expect(a.shows("插入位置")).toBe(true);
  expect(dy(a, "版本日志", "需求记录")).toBeLessThan(0);
  await a.drop();
  expect(dy(a, "版本日志", "需求记录")).toBeGreaterThan(0);
  expect(a.shows("插入位置")).toBe(false);
  await a.drag("label:需求记录", { y: dy(a, "需求记录", "空项目") });
  expect(dy(a, "空项目", "需求记录")).toBeGreaterThan(0);
  await a.wait(220);
  const saved = JSON.parse(a.storage()[workspaceKey]);
  expect(saved.sessions.spec.project).toBe("empty");
  expect(saved.sessions.log.position).toBe(0);
  const b = await openWeb({ ...config, storage: a.storage() });
  expect(dy(b, "空项目", "需求记录")).toBeGreaterThan(0);
});

test("项目拖动携带子会话，拖出列表取消，菜单同样可重排和移动", async () => {
  const a = await openWeb(setup());
  await a.drag("label:产品", { y: dy(a, "产品", "研发") - 6 });
  expect(dy(a, "产品", "上线准备")).toBeGreaterThan(0);
  expect(dy(a, "上线准备", "研发")).toBeGreaterThan(0);
  await a.drag("label:产品", { x: 300, y: 110 });
  expect(dy(a, "上线准备", "研发")).toBeGreaterThan(0);
  await a.press("整理 产品");
  await a.press("下移");
  expect(dy(a, "研发", "产品")).toBeGreaterThan(0);
  await a.rightClick("label:上线准备");
  await a.press("label:移动 上线准备 >> label:空项目");
  expect(dy(a, "空项目", "上线准备")).toBeGreaterThan(0);
});

test("拖动分栏即时调整宽度，折叠和宽度在重新打开后保留", async () => {
  const config = setup();
  const a = await openWeb(config);
  const before = bounds(a, "工作台侧栏").width;
  await a.dragAndHold("调整侧栏宽度", { x: 56 });
  expect(bounds(a, "工作台侧栏").width).toBe(before + 56);
  await a.drop();
  await a.press("收起侧栏");
  await a.wait(220);
  const b = await openWeb({ ...config, storage: a.storage() });
  expect(b.shows("工作台侧栏")).toBe(false);
  await b.press("打开侧栏");
  expect(bounds(b, "工作台侧栏").width).toBe(before + 56);
  await b.drag("调整侧栏宽度", { x: -200 });
  expect(bounds(b, "工作台侧栏").width).toBe(224);
});

test("Escape 撤销拖动预览，松开鼠标不会继续提交", async () => {
  const a = await openWeb(setup());
  await a.dragAndHold("label:版本日志", { y: dy(a, "版本日志", "需求记录") - 8 });
  expect(a.shows("插入位置")).toBe(true);
  await a.keyboard.press("escape");
  expect(a.shows("插入位置")).toBe(false);
  await a.drop();
  expect(dy(a, "需求记录", "版本日志")).toBeGreaterThan(0);
  const width = bounds(a, "工作台侧栏").width;
  await a.dragAndHold("调整侧栏宽度", { x: 38 });
  await a.keyboard.press("escape");
  await a.drop();
  expect(bounds(a, "工作台侧栏").width).toBe(width);
});

test("侧栏最窄时仍能折叠项目、打开会话并从同一项目新建聊天", async () => {
  const a = await openWeb({ ...setup(), width: 840, height: 660 });
  await a.drag("调整侧栏宽度", { x: -160 });
  const rail = bounds(a, "工作台侧栏");
  expect(rail.width).toBe(224);
  expect(a.shows("text:Ki")).toBe(true);
  await a.press("折叠 研发");
  expect(a.shows("label:需求记录")).toBe(false);
  await a.press("展开 研发");
  await a.press("label:需求记录");
  await a.waitFor("分享聊天");
  for (const name of ["更多", "搜索会话", "收起侧栏", "会话工具", "资料空间", "新建项目", "连接设置", "个人设置"]) {
    const item = bounds(a, name);
    expect(item.clipped).toBe(false);
    expect(item.x + item.width <= rail.x + rail.width).toBe(true);
  }
  await a.press("新建会话");
  expect(a.shows("分享聊天")).toBe(false);
  expect(a.shows("打开 需求记录")).toBe(true);
});
