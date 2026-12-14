import {
  expect,
  open,
  test,
  type OpenOptions,
  type StubResponse,
} from "nsh/test";
import {
  answer,
  choices,
  done,
  endpoint,
  fixture,
  frame,
  info,
  network,
  openDesktop,
  openWeb,
  pairWeb,
  payload,
  sent,
  started,
  storageOf,
  testCode,
  webHeaders,
  workspaceKey,
  type Fixtures,
} from "./helpers";

// Manual time drives timers and streamed responses without real services or sleeps.
function launch(options: OpenOptions = {}) {
  return openWeb(options);
}

test("项目工作台和侧栏", async () => {
  const a = await launch();
  expect(a.shows("SuperAgent")).toBe(true);
  await a.press("收起侧栏");
  expect(a.shows("搜索会话")).toBe(false);
  await a.press("打开侧栏");
  expect(a.shows("搜索会话")).toBe(true);
  await a.press("项目来源");
  expect(a.shows("Native Shell")).toBe(true);
  await a.press("Native Shell");
  await a.press("打开网址");
  expect(a.openedUrls()).toEqual(["https://nsh.dev/"]);
});

test("快捷键搜索与打开聊天", async () => {
  const a = await launch();
  await a.press("收起侧栏");
  await a.keyboard.press("mod+k");
  await a.type("搜索内容", "测试修复");
  await a.press("测试修复计划");
  expect(a.shows("分享聊天")).toBe(true);
  expect(a.texts().join(" ")).toContain("H01");
});

test("发消息、查看回复和分享", async () => {
  const a = await launch();
  await a.type("消息", "验收消息");
  await a.submit("消息");
  await a.waitFor("复制回复");
  await a.press("分享聊天");
  await a.press("复制 Markdown");
  expect(a.clipboard()).toContain("验收消息");
});

test("项目创建、项目草稿恢复", async () => {
  const a = await launch();
  await a.press("label:新建项目 >> nth=0");
  await a.type("项目名称", "设计系统");
  await a.type("项目说明", "使用中文");
  await a.press("创建项目");
  await a.type("消息", "设计草稿一");
  await a.waitUntil(() => JSON.stringify(a.storage()).includes("设计草稿一"));
  const b = await launch({ storage: a.storage() });
  expect(b.value("消息")).toBe("设计草稿一");
  await b.press("项目选项");
  await b.press("项目设置");
  expect(b.value("项目名称")).toBe("设计系统");
  expect(b.value("项目说明")).toBe("使用中文");
});

test("归档和还原", async () => {
  const a = await launch();
  await a.press("打开 Peri登录对接问题");
  await a.press("聊天选项");
  await a.press("归档聊天");
  expect(a.shows("打开 Peri登录对接问题")).toBe(false);
  await a.press("更多");
  await a.press("已归档");
  await a.press("Peri登录对接问题");
  expect(a.shows("分享聊天")).toBe(true);
  await a.press("返回项目");
  expect(a.shows("打开 Peri登录对接问题")).toBe(true);
});

test("来源增加、引用和移除", async () => {
  const a = await launch();
  await a.press("项目来源");
  await a.press("添加来源");
  await a.press("粘贴文字");
  await a.type("名称", "需求记录");
  await a.type("正文", "第三条要求");
  await a.press("保存来源");
  await a.press("需求记录");
  await a.press("在当前消息中引用");
  expect(a.shows("打开 Peri登录对接问题")).toBe(true);
  await a.press("需求记录");
  expect(a.shows("需求记录")).toBe(false);
});

test("附件不在纯文字分享里泄漏", async () => {
  const a = await launch();
  a.onPick(() => [{ name: "notes.txt", type: "text/plain", data: new TextEncoder().encode("仅本次引用") }]);
  await a.press("添加附件");
  await a.press("上传文本文件");
  expect(a.shows("notes.txt")).toBe(true);
  await a.type("消息", "用一句话概括");
  await a.press("发送");
  await a.waitFor("复制回复");
  await a.press("分享聊天");
  await a.press("复制 Markdown");
  expect(a.clipboard()).toContain("用一句话概括");
  expect(a.clipboard()).not.toContain("仅本次引用");
});

test("停止请求等待终态，确认后可继续发送", async () => {
  let count = 0;
  const a = await launch({
    network: network({
      ["POST " + endpoint + "send"]: () => count++ === 0 ? {
        body: started,
        parts: [{ body: frame({ type: "done", sessionId: "session-a", stopReason: "cancelled", text: "" }), delay: 1200 }],
      } : answer,
    }),
  });
  await a.type("消息", "第一轮");
  await a.press("发送");
  await a.waitFor("停止生成");
  await a.press("停止生成");
  expect(payload(a, "cancel")).toEqual({ turnId: payload(a, "send").turnId });
  expect(a.shows("已停止")).toBe(false);
  await a.waitFor("已停止");
  await a.type("消息", "第二轮");
  await a.keyboard.press("mod+enter");
  await a.waitFor("第一段内容");
  expect(sent(a, "send")).toHaveLength(2);
  expect(a.shows("停止生成")).toBe(false);
});

test("窄屏侧栏与搜索关闭", async () => {
  const a = await launch({ width: 390, height: 844 });
  await a.press("打开侧栏");
  await a.press("搜索会话");
  expect(a.shows("搜索内容")).toBe(true);
  await a.keyboard.press("escape");
  expect(a.shows("搜索内容")).toBe(false);
  expect(a.shows("打开侧栏")).toBe(true);
});

test("创建时提供精确模型标识，发送不附带会话设置", async () => {
  const a = await launch();
  await a.press("选择模型");
  await a.type("模型 ID", "beta");
  await a.press("应用于新会话");
  expect(sent(a, "prepare")).toHaveLength(0);
  await a.type("消息", "字数");
  await a.press("发送");
  await a.waitFor("复制回复");
  expect(payload(a, "prepare")).toEqual({ title: "字数", model: "beta" });
  expect(payload(a, "send")).toEqual({ sessionId: "session-a", turnId: payload(a, "send").turnId, text: "字数" });
  await a.press("复制回复");
  expect(a.clipboard()).toContain("第一段内容");
});

async function connected(send: StubResponse = answer, storage = storageOf(), extra: Fixtures = {}) {
  return openWeb({ storage, network: network({ ["POST " + endpoint + "send"]: send, ...extra }) });
}
function storageWith(...ids: string[]) {
  const w = fixture();
  for (const id of ids) w.sessions[id] = { project: "super" };
  return storageOf(w);
}

test("同源 web 配对前不发请求，配对后仅用本次网页凭据", async () => {
  const session = webHeaders["X-Peri-Web-Session"];
  const a = await open("../../App.tsx", {
    width: 1365,
    height: 1022,
    platform: "web",
    clock: {},
    storage: storageOf(),
    network: network({
      ["POST " + endpoint + "info"]: { body: info, headers: { "X-Peri-Web-Session": session } },
    }),
  });
  await a.waitFor("本次配对码");
  expect(a.requests()).toHaveLength(0);
  await pairWeb(a);
  await a.waitFor("消息");
  expect(Object.values(sent(a, "info")[0].headers)).toContain("Bearer " + testCode);
  expect(Object.values(sent(a, "list")[0].headers)).toContain("Bearer " + session);
  expect(JSON.stringify(a.storage())).not.toContain(session);
  expect(JSON.stringify(a.storage())).not.toContain(testCode);
  expect(a.shows("SuperAgent")).toBe(true);
  expect(a.shows("服务未就绪")).toBe(false);
  expect(sent(a, "info")).toHaveLength(1);
  expect(sent(a, "list")).toHaveLength(1);
});

test("网页没有收到启动凭据时不把配对码用于历史请求", async () => {
  const a = await open("../../App.tsx", {
    platform: "web",
    clock: {},
    network: network({ ["POST " + endpoint + "info"]: { body: info } }),
  });
  await pairWeb(a);
  await a.waitFor("重试连接");
  expect(a.shows("未收到有效的网页凭据，请检查本机服务版本")).toBe(true);
  expect(sent(a, "list")).toHaveLength(0);
});

test("同源 web 配对失败后可在欢迎卡片重试", async () => {
  let tries = 0;
  const a = await open("../../App.tsx", {
    width: 1365,
    height: 1022,
    platform: "web",
    clock: {},
    storage: storageOf(),
    network: {
      ["POST " + endpoint + "info"]: () => {
        tries++;
        return tries === 1 ? { status: 503, body: { error: "服务未就绪" } } : { body: info, headers: webHeaders };
      },
      ["POST " + endpoint + "list"]: { body: { sessions: [] } },
    },
  });
  await pairWeb(a);
  await a.waitFor("重试连接");
  expect(a.shows("SuperAgent")).toBe(false);
  expect(a.shows("服务未就绪")).toBe(true);
  await a.press("重试连接");
  await a.waitFor("消息");
  expect(a.shows("SuperAgent")).toBe(true);
  expect(sent(a, "info")).toHaveLength(2);
});

test("桌面启动不自动连接，保留配对入口", async () => {
  const a = await open("../../App.tsx", {
    width: 1365,
    height: 1022,
    platform: "linux",
    clock: {},
    storage: storageOf(),
    network: network(),
  });
  expect(a.shows("SuperAgent")).toBe(false);
  expect(a.requests()).toHaveLength(0);
  await a.press("连接 Peri");
  expect(a.shows("桌面配对码")).toBe(true);
  await a.type("桌面配对码", testCode);
  await a.press("连接本机 Peri");
  await a.waitFor("消息");
  expect(a.shows("SuperAgent")).toBe(true);
});

test("欢迎卡片不写入演示存储或伪造连接", async () => {
  const a = await open("../../App.tsx", {
    width: 1365,
    height: 1022,
    platform: "web",
    clock: {},
    network: {
      ["POST " + endpoint + "info"]: { status: 502, body: { error: "Peri 未运行" } },
    },
  });
  await pairWeb(a);
  await a.waitFor("重试连接");
  expect(a.shows("SuperAgent")).toBe(false);
  expect(a.shows("Peri 未运行")).toBe(true);
  expect(a.storage()[workspaceKey]).toBe(undefined);
});

test("web 可查看工作区状态，不能手动改端口，不显示已用配对码", async () => {
  const a = await openWeb();
  await a.press("连接设置");
  expect(a.shows("本机端口")).toBe(false);
  expect(a.shows("桌面配对码")).toBe(false);
  expect(a.value("本次配对码")).toBe("");
  expect(a.texts().join(" ")).toContain(info.cwd);
});

test("欢迎卡片在手机宽度内完整显示", async () => {
  const a = await open("../../App.tsx", {
    width: 390,
    height: 844,
    platform: "web",
    clock: {},
    network: {
      ["POST " + endpoint + "info"]: { status: 502, body: { error: "Peri 未运行" } },
    },
  });
  await pairWeb(a);
  await a.waitFor("重试连接");
  expect(a.layout("text:暂时无法打开工作区")?.clipped).toBe(false);
  expect(a.layout("text:重试连接")?.clipped).toBe(false);
  expect(a.layout("text:Peri 未运行")?.clipped).toBe(false);
});

test("同源 web 配对后保留工作区草稿，不保存配对码", async () => {
  const a = await openWeb();
  await a.type("消息", "本机草稿");
  await a.waitUntil(() => JSON.stringify(a.storage()).includes("本机草稿"));
  expect(JSON.stringify(a.storage())).not.toContain(testCode);
  const b = await openWeb({ storage: a.storage() });
  expect(b.value("消息")).toBe("本机草稿");
});

test("Mini 碎片行合并和同会话追问", async () => {
  const a = await connected({
    body: started + '{"type":"del',
    parts: [
      { body: 'ta","text":"第一"}\n', delay: 150 },
      { body: done("第一段内容"), delay: 450 },
    ],
  });
  await a.type("消息", "请解释");
  await a.press("发送");
  await a.wait(220);
  expect(a.texts().join(" ")).toContain("第一");
  expect(a.shows("停止生成")).toBe(true);
  await a.waitFor("复制回复");
  await a.press("复制回复");
  expect(a.clipboard()).toBe("第一段内容");
  await a.type("消息", "继续");
  await a.submit("消息");
  await a.waitUntil(() => sent(a, "send").length === 2);
  expect(payload(a, "send")).toMatchObject({ sessionId: "session-a", text: "继续" });
});
const permission = frame({
  type: "permission",
  requestId: "r1",
  title: "写入新文件",
  input: { path: "sample.txt" },
  options: [
    { id: "approve", name: "允许本次", kind: "allow_once" },
    { id: "deny", name: "拒绝本次", kind: "reject_once" },
  ],
});

test("审批需要明确选择，按 Escape 只拒绝这一次", async () => {
  const a = await connected({ body: started + permission, parts: [{ body: done("已拒绝"), delay: 1200 }] });
  await a.type("消息", "写点东西");
  await a.press("发送");
  await a.waitFor("仅允许本次");
  expect(sent(a, "permission")).toHaveLength(0);
  await a.keyboard.press("escape");
  await a.waitUntil(() => sent(a, "permission").length > 0);
  expect(sent(a, "permission")).toHaveLength(1);
  expect(payload(a, "permission")).toMatchObject({
    turnId: payload(a, "send").turnId,
    requestId: "r1",
    optionId: "deny",
  });
  await a.waitFor("复制回复");
  expect(JSON.stringify(a.storage())).not.toContain("sample.txt");
});

test("同意审批必须携带当前回合标识", async () => {
  const a = await connected({ body: started + permission, parts: [{ body: done("已完成"), delay: 1200 }] });
  await a.type("消息", "处理任务");
  await a.press("发送");
  await a.waitFor("仅允许本次");
  await a.press("仅允许本次");
  expect(sent(a, "permission")).toHaveLength(1);
  expect(payload(a, "permission")).toMatchObject({
    turnId: payload(a, "send").turnId,
    requestId: "r1",
    optionId: "approve",
  });
  await a.waitFor("复制回复");
});

test("关闭连接设置不改变活动请求地址与认证", async () => {
  const a = await openDesktop();
  await a.press("连接设置");
  await a.clear("本机端口");
  await a.type("本机端口", "49169");
  await a.clear("桌面配对码");
  await a.type("桌面配对码", "cancelled-code");
  await a.keyboard.press("escape");
  await a.type("消息", "发送到最初的服务");
  await a.press("发送");
  await a.waitFor("复制回复");
  expect(sent(a, "send")).toHaveLength(1);
  const headers = sent(a, "send")[0].headers;
  expect(Object.values(headers)).toContain("Bearer " + testCode);
  expect(Object.values(headers)).toContain(info.instanceId);
});

test("失败输入能恢复已引用的文件", async () => {
  const a = await connected({ status: 503, body: { error: "服务离线" } });
  a.onPick(() => [{ name: "test.txt", type: "text/plain", data: new TextEncoder().encode("文件内容") }]);
  await a.press("添加附件");
  await a.press("上传文本文件");
  await a.press("发送");
  await a.waitFor("恢复输入");
  expect(payload(a, "send").text).toContain("文件内容");
  await a.press("恢复输入");
  await a.press("收起侧栏");
  expect(a.shows("label:test.txt")).toBe(true);
});

test("在模型菜单重新确认时保留已选模型", async () => {
  const a = await connected();
  await a.press("选择模型");
  await a.type("模型 ID", "beta");
  await a.press("应用于新会话");
  await a.press("选择模型");
  expect(a.value("模型 ID")).toBe("beta");
  await a.press("应用于新会话");
  await a.type("消息", "用刚选的模型回答");
  await a.press("发送");
  await a.waitFor("复制回复");
  expect(payload(a, "prepare").model).toBe("beta");
  expect(payload(a, "send").sessionId).toBe("session-a");
});

test("来源页的消息附件仍然进入草稿", async () => {
  const a = await launch();
  await a.press("项目来源");
  await a.press("添加附件");
  await a.press("粘贴文字");
  await a.type("名称", "当前引用");
  await a.type("正文", "作为上下文");
  await a.press("保存来源");
  await a.press("最近聊天");
  expect(a.shows("label:当前引用")).toBe(true);
});

test("无效链接不写入工作区", async () => {
  const a = await launch();
  await a.press("项目来源");
  await a.press("添加来源");
  await a.press("添加链接");
  await a.type("名称", "错误地址");
  await a.type("网址", "不是完整网址");
  await a.press("保存来源");
  expect(a.shows("保存来源")).toBe(true);
  await a.keyboard.press("escape");
  expect(a.shows("label:错误地址")).toBe(false);
  expect(a.openedUrls()).toHaveLength(0);
});

test("取消选择文件不修改草稿", async () => {
  const a = await launch();
  a.onPick(() => null);
  await a.type("消息", "临时草稿");
  await a.press("添加附件");
  await a.press("上传文本文件");
  expect(a.picks()).toHaveLength(1);
  await a.keyboard.press("escape");
  expect(a.value("消息")).toBe("临时草稿");
});

test("个人显示名重启保留，项目分享只含标题和来源", async () => {
  const a = await launch();
  await a.press("个人设置");
  await a.clear("本地显示名");
  await a.type("本地显示名", "小明");
  await a.press("保存");
  await a.waitUntil(() => JSON.stringify(a.storage()).includes("小明"));
  const b = await launch({ storage: a.storage() });
  await b.press("个人设置");
  expect(b.value("本地显示名")).toBe("小明");
  await b.press("关闭");
  await b.press("项目选项");
  await b.press("分享项目摘要");
  await b.press("复制 Markdown");
  expect(b.clipboard()).toContain("SuperAgent");
  expect(b.clipboard()).toContain("https://nsh.dev/");
  expect(b.clipboard()).not.toContain("H01");
  expect(b.clipboard()).not.toContain("小明");
});

test("前后台切换立即保存待发草稿", async () => {
  const a = await launch();
  await a.type("消息", "尚未发送");
  await a.setLifecycle("background");
  const b = await launch({ storage: a.storage() });
  expect(b.value("消息")).toBe("尚未发送");
});

test("Mini 在分段响应丢失末帧时保留可恢复的草稿", async () => {
  const a = await connected({ body: started + frame({ type: "delta", text: "未完成的响应" }) });
  await a.type("消息", "可恢复问题");
  await a.press("发送");
  await a.waitFor("恢复输入");
  expect(a.texts().join(" ")).toContain("未完成的响应");
  await a.press("恢复输入");
  expect(a.value("消息")).toBe("可恢复问题");
});

test("发送期间不能重复提交", async () => {
  const a = await connected({ body: started, parts: [{ body: done("正常完成"), delay: 900 }] });
  await a.type("消息", "只发一次");
  await a.submit("消息");
  await a.waitFor("停止生成");
  await a.type("消息", "下一条草稿");
  await a.keyboard.press("mod+enter");
  await a.waitFor("复制回复");
  expect(sent(a, "send")).toHaveLength(1);
  expect(a.value("消息")).toBe("下一条草稿");
});

test("新建会话标题只取草稿文本，默认模型不显式指定", async () => {
  const w = fixture();
  w.projects[1].instructions = "项目详细说明";
  w.drafts["p:super"].sources = ["nsh"];
  const a = await launch({ storage: storageOf(w) });
  const title = "这是一条消息".repeat(8);
  await a.type("消息", title + "更多");
  await a.press("发送");
  await a.waitFor("复制回复");
  expect(payload(a, "prepare")).toEqual({ title });
  expect(payload(a, "send").text).toContain("项目详细说明");
  expect(payload(a, "send").text).toContain("https://nsh.dev/");
});

test("桌面端可从入口打开本机网页", async () => {
  const a = await openDesktop();
  await a.press("更多");
  await a.press("打开桌面应用");
  await a.press("打开网页版");
  expect(a.openedUrls()).toEqual(["http://127.0.0.1:49168/"]);
});

test("Web 启动已配置桌面程序时不传可执行路径", async () => {
  const a = await launch({
    platform: "web",
    network: {
      ["POST " + endpoint + "info"]: { body: info, headers: webHeaders },
      ["POST " + endpoint + "list"]: { body: { sessions: [] } },
      ["POST " + endpoint + "desktop"]: { body: { opened: true } },
    },
  });
  await a.press("更多");
  await a.press("打开桌面应用");
  await a.press("启动桌面应用");
  expect(sent(a, "desktop")).toHaveLength(1);
  expect(payload(a, "desktop")).toEqual({});
});

test("删除未发送的来源时同时取消引用", async () => {
  const a = await launch();
  await a.press("项目来源");
  await a.press("Native Shell");
  await a.press("在当前消息中引用");
  expect(a.shows("label:Native Shell")).toBe(true);
  await a.press("项目来源");
  await a.press("text:https://nsh.dev/");
  await a.press("删除来源");
  await a.press("确认删除这份本地资料");
  expect(a.shows("label:Native Shell")).toBe(false);
  await a.press("最近聊天");
  expect(a.shows("label:Native Shell")).toBe(false);
});

test("历史会话直接恢复同一会话标识，不创建分支", async () => {
  const a = await connected({ body: answer.body.replaceAll("session-a", "original") }, storageWith("original"), {
    ["POST " + endpoint + "list"]: { body: { sessions: [{ sessionId: "original", title: "旧会话" }] } },
    ["POST " + endpoint + "load"]: { body: { sessionId: "original", status: "idle", messages: [{ role: "user", text: "原始记录" }] } },
    ["POST " + endpoint + "prepare"]: { body: { ...choices, sessionId: "original" } },
  });
  await a.press("更多");
  await a.press("Peri 会话");
  await a.press("label:旧会话 >> nth=0");
  await a.waitFor("原始记录");
  expect(payload(a, "load")).toMatchObject({ sessionId: "original" });
  expect(sent(a, "prepare")).toHaveLength(0);
  await a.type("消息", "继续旧话题");
  await a.press("发送");
  await a.waitFor("复制回复");
  expect(a.shows("创建分支并继续")).toBe(false);
  expect(a.shows("仅查看历史")).toBe(false);
  expect(payload(a, "prepare")).toEqual({ sessionId: "original" });
  expect(sent(a, "send")).toHaveLength(1);
  expect(payload(a, "send")).toMatchObject({ sessionId: "original", text: "继续旧话题" });
});

test("历史会话恢复失败时保留只读历史并显示错误", async () => {
  const a = await connected(answer, storageWith("original"), {
    ["POST " + endpoint + "list"]: { body: { sessions: [{ sessionId: "original", title: "旧会话" }] } },
    ["POST " + endpoint + "load"]: { body: { sessionId: "original", status: "idle", messages: [{ role: "user", text: "原始记录" }] } },
    ["POST " + endpoint + "prepare"]: { status: 502, body: { error: "会话不存在或工作目录不匹配" } },
  });
  await a.press("更多");
  await a.press("Peri 会话");
  await a.press("label:旧会话 >> nth=0");
  await a.waitFor("原始记录");
  await a.type("消息", "继续旧话题");
  await a.press("发送");
  await a.waitFor("会话不存在或工作目录不匹配");
  expect(a.shows("原始记录")).toBe(true);
  expect(a.shows("创建分支并继续")).toBe(false);
  expect(a.shows("仅查看历史")).toBe(false);
  expect(sent(a, "send")).toHaveLength(0);
});

test("恢复失败输入前要确认是否覆盖新草稿", async () => {
  const a = await connected({ status: 502, body: { error: "暂时不可用" } });
  await a.type("消息", "失败消息");
  await a.press("发送");
  await a.waitFor("恢复输入");
  await a.clear("消息");
  await a.type("消息", "另一条消息");
  await a.press("恢复输入");
  await a.press("保留现有草稿");
  expect(a.value("消息")).toBe("另一条消息");
  await a.press("恢复输入");
  await a.press("替换当前草稿");
  expect(a.value("消息")).toBe("失败消息");
});

test("会话准备期间移除附件会取消本次发送", async () => {
  const a = await connected(answer, undefined, {
    ["POST " + endpoint + "prepare"]: { body: { ...choices, sessionId: "session-a" }, delay: 1200 },
  });
  a.onPick(() => [
    { name: "private.txt", type: "text/plain", data: new TextEncoder().encode("不发送此内容") },
  ]);
  await a.press("添加附件");
  await a.press("上传文本文件");
  await a.type("消息", "尚在准备");
  await a.press("发送");
  await a.waitUntil(() => sent(a, "prepare").length === 1);
  await a.press("private.txt");
  await a.wait(1300);
  expect(sent(a, "send")).toHaveLength(0);
  expect(a.value("消息")).toBe("尚在准备");
});

test("损坏的存储不会触发以示例覆盖", async () => {
  const a = await open("../../App.tsx", {
    width: 1365,
    height: 1022,
    platform: "web",
    clock: {},
    storage: { [workspaceKey]: "{" },
    network: network(),
  });
  await pairWeb(a);
  await a.waitFor("检查本地数据");
  await a.press("检查本地数据");
  await a.waitFor("导出未读取的记录");
  expect(a.storage()[workspaceKey]).toBe("{");
  await a.press("导出未读取的记录");
  await a.press("关闭");
  expect(a.shows("检查本地数据")).toBe(true);
});

test("备份不需要连接模型或读取桌面配对码", async () => {
  const a = await launch();
  const before = a.requests().length;
  await a.press("个人设置");
  await a.press("本地数据");
  expect(a.shows("备份当前工作区")).toBe(true);
  expect(a.requests()).toHaveLength(before);
});

test("项目重命名后回到正确的项目和草稿", async () => {
  const a = await launch();
  await a.type("消息", "项目草稿");
  await a.press("项目选项");
  await a.press("项目设置");
  await a.type("项目名称", " 桌面版");
  await a.press("保存更改");
  expect(a.texts().join(" ")).toContain("桌面版");
  expect(a.value("消息")).toBe("项目草稿");
  await a.press("Math Agent");
  await a.press("SuperAgent 桌面版");
  expect(a.value("消息")).toBe("项目草稿");
  expect(a.shows("消息")).toBe(true);
});

test("重开本机工作区先确认连接，不保存密钥或自动联网", async () => {
  const a = await openDesktop();
  await a.type("消息", "上次的草稿");
  await a.wait(300);
  const b = await open("../../App.tsx", {
    width: 1365,
    height: 1022,
    platform: "linux",
    clock: {},
    storage: a.storage(),
    network: network(),
  });
  expect(b.shows("连接你的工作区")).toBe(true);
  expect(b.requests()).toHaveLength(0);
  await b.press("连接 Peri");
  expect(b.value("桌面配对码")).toBe("");
  expect(JSON.stringify(a.storage())).not.toContain(testCode);
});

test("发送前可取消准备，迟到的会话不能发出消息", async () => {
  const a = await connected(answer, undefined, {
    ["POST " + endpoint + "prepare"]: { body: { ...choices, sessionId: "session-a" }, delay: 1200 },
  });
  await a.type("消息", "暂缓发送");
  await a.press("发送");
  await a.waitFor("取消发送");
  await a.press("取消发送");
  await a.wait(1400);
  expect(sent(a, "send")).toHaveLength(0);
  expect(a.value("消息")).toBe("暂缓发送");
  expect(a.shows("发送")).toBe(true);
});

test("切换项目后不发送迟到的创建结果", async () => {
  const a = await connected(answer, undefined, {
    ["POST " + endpoint + "prepare"]: { body: { sessionId: "late" }, delay: 1000 },
  });
  await a.type("消息", "旧项目消息");
  await a.press("发送");
  await a.waitUntil(() => sent(a, "prepare").length === 1);
  await a.press("Math Agent");
  await a.wait(1200);
  expect(a.value("消息")).toBe("");
  expect(sent(a, "send")).toHaveLength(0);
  await a.press("SuperAgent");
  expect(a.value("消息")).toBe("旧项目消息");
});

test("再次打开 Peri 会话以远端历史为准，本地只保留失败草稿", async () => {
  const a = await connected({ status: 502, body: { error: "暂时不可用" } }, storageWith("session-a"), {
    ["POST " + endpoint + "list"]: { body: { sessions: [{ sessionId: "session-a", title: "旧会话" }] } },
    ["POST " + endpoint + "load"]: { body: { sessionId: "session-a", status: "idle", messages: [{ role: "user", text: "原始记录" }] } },
  });
  await a.press("更多");
  await a.press("Peri 会话");
  await a.press("label:旧会话 >> nth=0");
  await a.waitFor("原始记录");
  await a.type("消息", "失败消息");
  await a.press("发送");
  await a.waitFor("恢复输入");
  await a.wait(500);
  const raw = a.storage()[workspaceKey];
  const stored = JSON.parse(raw);
  expect(stored.threads).toBe(undefined);
  expect(stored.messages).toBe(undefined);
  expect(JSON.stringify(stored.sessions)).not.toContain("失败消息");
  expect(stored.drafts["t:session-a"].text).toBe("失败消息");
  await a.press("更多");
  await a.press("Peri 会话");
  await a.press("label:旧会话 >> nth=0");
  await a.waitFor("原始记录");
  expect(a.shows("备份到归档并更新")).toBe(false);
  expect(a.value("消息")).toBe("失败消息");
  const saved = JSON.parse(a.storage()[workspaceKey]);
  expect(saved.sessions["session-a"]).toMatchObject({ project: "super" });
  expect(JSON.stringify(saved)).not.toContain("原始记录");
  expect(saved.drafts["t:session-a"].text).toBe("失败消息");
});

test("审批期间保留正在编辑的资料", async () => {
  const a = await connected({
    body: started,
    parts: [
      { body: permission, delay: 5000 },
      { body: done("ok"), delay: 10000 },
    ],
  });
  await a.type("消息", "帮我写入一个文件");
  await a.press("发送");
  await a.waitFor("停止生成");
  await a.press("添加附件");
  await a.press("粘贴文字");
  await a.type("名称", "长资料");
  await a.type("正文", "认真写的笔记");
  await a.wait(5500);
  await a.waitFor("仅允许本次");
  await a.press("拒绝本次请求");
  await a.waitFor("正文");
  expect(a.value("正文")).toBe("认真写的笔记");
});

test("窄屏侧栏中的快捷键不会发出隐藏的草稿", async () => {
  const a = await launch({ width: 390, height: 844 });
  await a.type("消息", "窄屏消息");
  await a.press("打开侧栏");
  await a.keyboard.press("mod+enter");
  await a.wait(500);
  expect(a.shows("停止生成")).toBe(false);
  expect(a.value("消息")).toBe("窄屏消息");
});

test("存储异常时不能用快捷键打开示例", async () => {
  const a = await open("../../App.tsx", {
    width: 1365,
    height: 1022,
    platform: "web",
    clock: {},
    storage: { [workspaceKey]: "{" },
    network: network(),
  });
  await pairWeb(a);
  await a.waitFor("重试连接");
  await a.keyboard.press("mod+k");
  expect(a.shows("搜索内容")).toBe(false);
});

test("生成中关闭后重开从 Peri 拉取历史，不保留本地发送副本", async () => {
  const list = {
    ["POST " + endpoint + "list"]: {
      body: { sessions: [{ sessionId: "session-a", title: "中途退出" }] },
    },
  };
  const a = await launch({
    network: network({
      ...list,
      ["POST " + endpoint + "send"]: { body: started, parts: [{ body: done("第一段内容"), delay: 5000 }] },
    }),
  });
  await a.type("消息", "中途退出");
  await a.press("发送");
  await a.waitFor("停止生成");
  await a.setLifecycle("background");
  const before = a.storage()[workspaceKey];
  expect(before).not.toContain("中途退出");
  const b = await launch({
    storage: a.storage(),
    network: network({
      ...list,
      ["POST " + endpoint + "load"]: {
        body: {
          sessionId: "session-a", status: "idle",
          messages: [
            { role: "user", text: "中途退出" },
            { role: "assistant", text: "Peri 已保存的部分" },
          ],
        },
      },
    }),
  });
  await b.press("label:中途退出 >> nth=0");
  await b.waitFor("Peri 已保存的部分");
  expect(b.value("消息")).toBe("");
});

test("真实工作区解析失败时保留原数据备份入口", async () => {
  const a = await open("../../App.tsx", {
    width: 1365,
    height: 1022,
    platform: "web",
    clock: {},
    storage: { [workspaceKey]: "{" },
    network: network(),
  });
  await pairWeb(a);
  await a.waitFor("检查本地数据");
  await a.press("检查本地数据");
  await a.waitFor("导出未读取的记录");
  expect(a.storage()[workspaceKey]).toBe("{");
});

test("跨项目新建会话不继承其他项目指定的模型", async () => {
  const a = await connected();
  await a.press("选择模型");
  await a.type("模型 ID", "beta");
  await a.press("应用于新会话");
  await a.press("新建项目 >> nth=0");
  await a.type("项目名称", "新分组");
  await a.press("创建项目");
  await a.press("选择模型");
  expect(a.value("模型 ID")).toBe("");
  await a.press("关闭");
  await a.type("消息", "新项目提问");
  await a.press("发送");
  await a.waitFor("复制回复");
  expect(sent(a, "prepare")).toHaveLength(1);
  expect(payload(a, "prepare")).toEqual({ title: "新项目提问" });
});

test("发送失败后重读历史再向同一会话发送", async () => {
  const a = await connected({ body: started + frame({ type: "error", error: "服务不可用" }) });
  await a.type("消息", "请重试");
  await a.press("发送");
  await a.waitFor("恢复输入");
  await a.press("恢复输入");
  await a.press("发送");
  await a.waitUntil(() => sent(a, "send").length === 2);
  expect(payload(a, "prepare").sessionId).toBe("session-a");
  expect(payload(a, "load")).toEqual({ sessionId: "session-a" });
});

test("取消连接失败时不会误报已停止", async () => {
  const a = await connected({ body: started, parts: [{ body: done("结果"), delay: 9000 }] }, undefined, {
    ["POST " + endpoint + "cancel"]: { status: 503, body: { error: "服务离线" } },
  });
  await a.type("消息", "延时测试");
  await a.press("发送");
  await a.waitFor("停止生成");
  await a.press("停止生成");
  await a.wait(9100);
  expect(a.texts().join(" ")).toContain("未确认停止");
});
