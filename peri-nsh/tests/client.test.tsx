import {
  expect,
  open,
  test,
  type App,
  type OpenOptions,
  type StubResponse,
  type StubRequest,
} from "nsh/test";

// Manual time drives timers and streamed responses without real services or sleeps.
async function launch(options: OpenOptions = {}) {
  return open("../App.tsx", { width: 1365, height: 1022, platform: "linux", clock: {}, ...options });
}

test("项目工作台和侧栏", async () => {
  const a = await launch();
  expect(a.shows("SuperAgent")).toBe(true);
  await a.press("收起侧栏");
  expect(a.shows("搜索聊天")).toBe(false);
  await a.press("打开侧栏");
  expect(a.shows("搜索聊天")).toBe(true);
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
  await a.type("搜索内容", "H01");
  await a.press("测试修复计划");
  expect(a.shows("分享聊天")).toBe(true);
  expect(a.texts().join(" ")).toContain("H01");
});

test("发消息、查看回复和分享", async () => {
  const a = await launch();
  await a.press("新聊天");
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
  await a.press("新聊天");
  await a.press("添加附件");
  await a.press("上传文件或图片");
  expect(a.shows("notes.txt")).toBe(true);
  await a.type("消息", "用一句话概括");
  await a.press("发送");
  await a.waitFor("复制回复");
  await a.press("分享聊天");
  await a.press("复制 Markdown");
  expect(a.clipboard()).toContain("用一句话概括");
  expect(a.clipboard()).not.toContain("仅本次引用");
});

test("停止后仍可继续发送", async () => {
  const a = await launch();
  await a.press("新聊天");
  await a.type("消息", "第一轮");
  await a.press("发送");
  await a.press("停止生成");
  await a.waitFor("恢复输入");
  await a.press("恢复输入");
  expect(a.value("消息")).toBe("第一轮");
  await a.clear("消息");
  await a.type("消息", "第二轮");
  await a.keyboard.press("mod+enter");
  await a.waitUntil(() => a.count("复制回复") === 2);
  expect(a.shows("停止生成")).toBe(false);
});

test("聊天和工作切换恢复上一个项目", async () => {
  const a = await launch();
  await a.press("label:聊天");
  await a.type("消息", "个人草稿");
  await a.press("label:工作");
  expect(a.shows("打开 Peri登录对接问题")).toBe(true);
  await a.press("label:聊天");
  expect(a.value("消息")).toBe("个人草稿");
});

test("窄屏侧栏与搜索关闭", async () => {
  const a = await launch({ width: 390, height: 844 });
  await a.press("打开侧栏");
  await a.press("搜索聊天");
  expect(a.shows("搜索内容")).toBe(true);
  await a.keyboard.press("escape");
  expect(a.shows("搜索内容")).toBe(false);
  expect(a.shows("打开侧栏")).toBe(true);
});

test("模型和插件", async () => {
  const a = await launch();
  await a.press("新聊天");
  await a.press("选择模型");
  await a.press("Peri Local");
  await a.press("High");
  await a.press("确定");
  expect(a.shows("Peri Local")).toBe(true);
  expect(a.shows("High")).toBe(true);
  await a.press("插件");
  await a.press("文本统计");
  await a.press("完成 · 已选 1 个插件");
  await a.type("消息", "字数");
  await a.press("发送");
  await a.waitFor("复制回复");
  await a.press("复制回复");
  expect(a.clipboard()).toContain("2 个字符");
});

const endpoint = "http://127.0.0.1:49168/api/";
const testCode = "temporary-test-token";
const choices = {
  model: "alpha",
  effort: "low",
  models: [
    { id: "alpha", name: "Alpha" },
    { id: "beta", name: "Beta" },
  ],
  efforts: [
    { id: "low", name: "Low" },
    { id: "high", name: "High" },
  ],
};
const info = { version: "1", cwd: "/tmp/peri-nsh-test", desktop: true, instanceId: "test-instance-a" };
const frame = (value: object) => JSON.stringify(value) + "\n";
const started = frame({ type: "session", sessionId: "session-a" });
const done = (text: string) => frame({ type: "done", sessionId: "session-a", stopReason: "end_turn", text });
const answer = { body: started + frame({ type: "delta", text: "第一" }) + done("第一段内容") };

type Fixtures = Record<string, StubResponse | ((r: StubRequest) => StubResponse)>;
async function connected(
  send: StubResponse = answer,
  storage?: Record<string, string>,
  extra: Fixtures = {},
) {
  const key = "POST " + endpoint;
  const a = await launch({
    storage,
    network: {
      [key + "info"]: { body: info },
      [key + "list"]: { body: { sessions: [] } },
      [key + "prepare"]: { body: { ...choices, sessionId: "session-a" } },
      [key + "plugins"]: { body: [{ id: "calc", name: "统计插件", description: "测试用例", enabled: true }] },
      [key + "send"]: send,
      [key + "permission"]: { body: { ok: true } },
      [key + "cancel"]: { body: { ok: true } },
      ...extra,
    },
  });
  await a.press("Peri 连接");
  await a.type("桌面配对码", testCode);
  await a.press("连接本机 Peri");
  await a.waitFor("消息", { timeout: 1000 });
  return a;
}
const sent = (a: App, route: string) => a.requests().filter((r) => r.url === endpoint + route);
const payload = (a: App, route: string) => JSON.parse(sent(a, route).at(-1)?.body ?? "null");
test("模拟 ACP 连接在演示与本机间隔离草稿与配对码", async () => {
  const a = await connected();
  expect(a.shows("SuperAgent")).toBe(false);
  await a.type("消息", "本机草稿");
  await a.press("Peri 连接");
  await a.press("切换到演示模式");
  expect(a.shows("SuperAgent")).toBe(true);
  expect(JSON.stringify(a.storage())).not.toContain(testCode);
  expect(a.texts().join(" ")).not.toContain("本机草稿");
  const b = await connected(answer, a.storage());
  expect(b.value("消息")).toBe("本机草稿");
});

test("模拟 ACP 碎片行合并和同会话追问", async () => {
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
    { id: "allow_once", name: "仅允许这一次", kind: "allow_once" },
    { id: "reject_once", name: "不允许这一次", kind: "reject_once" },
  ],
});

test("审批需要明确选择，按 Escape 只拒绝这一次", async () => {
  const a = await connected({ body: started + permission, parts: [{ body: done("已拒绝"), delay: 1200 }] });
  await a.type("消息", "写点东西");
  await a.press("发送");
  await a.waitFor("仅允许这一次");
  expect(sent(a, "permission")).toHaveLength(0);
  await a.keyboard.press("escape");
  await a.waitUntil(() => sent(a, "permission").length > 0);
  expect(sent(a, "permission")).toHaveLength(1);
  expect(payload(a, "permission")).toMatchObject({
    turnId: payload(a, "send").turnId,
    requestId: "r1",
    optionId: null,
  });
  await a.waitFor("复制回复");
  expect(JSON.stringify(a.storage())).not.toContain("sample.txt");
});

test("同意审批必须携带当前回合标识", async () => {
  const a = await connected({ body: started + permission, parts: [{ body: done("已完成"), delay: 1200 }] });
  await a.type("消息", "处理任务");
  await a.press("发送");
  await a.waitFor("仅允许这一次");
  await a.press("仅允许这一次");
  expect(sent(a, "permission")).toHaveLength(1);
  expect(payload(a, "permission")).toMatchObject({
    turnId: payload(a, "send").turnId,
    requestId: "r1",
    optionId: "allow_once",
  });
  await a.waitFor("复制回复");
});

test("关闭连接设置不改变活动请求地址与认证", async () => {
  const a = await connected();
  await a.press("Peri 连接");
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

test("失败输入能恢复已引用的文件与插件", async () => {
  const a = await connected({ status: 503, body: { error: "服务离线" } });
  a.onPick(() => [{ name: "test.txt", type: "text/plain", data: new TextEncoder().encode("文件内容") }]);
  await a.press("添加附件");
  await a.press("上传文件或图片");
  await a.press("插件");
  await a.waitFor("统计插件");
  await a.press("统计插件");
  await a.press("完成 · 已选 1 个插件");
  await a.press("发送");
  await a.waitFor("恢复输入");
  expect(payload(a, "send").pluginIds).toEqual(["calc"]);
  expect(payload(a, "send").text).toContain("文件内容");
  await a.press("恢复输入");
  await a.press("收起侧栏");
  expect(a.shows("label:test.txt")).toBe(true);
  expect(a.shows("label:统计插件")).toBe(true);
});

test("在模型菜单重新确认时保留已选模型", async () => {
  const a = await connected();
  await a.press("选择模型");
  await a.waitFor("Beta");
  await a.press("Beta");
  await a.press("确定");
  await a.press("选择模型");
  await a.waitFor("Beta");
  await a.press("确定");
  await a.type("消息", "用刚选的模型回答");
  await a.press("发送");
  await a.waitFor("复制回复");
  expect(payload(a, "send").model).toBe("beta");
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
  await a.press("项目聊天");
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
  await a.press("新聊天");
  await a.type("消息", "临时草稿");
  await a.press("添加附件");
  await a.press("上传文件或图片");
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
  expect(b.shows("小明")).toBe(true);
  await b.press("分享");
  await b.press("复制 Markdown");
  expect(b.clipboard()).toContain("SuperAgent");
  expect(b.clipboard()).toContain("https://nsh.dev/");
  expect(b.clipboard()).not.toContain("H01");
  expect(b.clipboard()).not.toContain("小明");
});

test("前后台切换立即保存待发草稿", async () => {
  const a = await launch();
  await a.press("新聊天");
  await a.type("消息", "尚未发送");
  await a.setLifecycle("background");
  const b = await launch({ storage: a.storage() });
  expect(b.value("消息")).toBe("尚未发送");
});

test("模拟 ACP 在分段响应丢失末帧时保留可恢复的草稿", async () => {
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

test("模型只发送已明确指定的变更", async () => {
  const a = await connected();
  await a.press("选择模型");
  await a.waitFor("Beta");
  await a.press("Beta");
  await a.press("确定");
  await a.type("消息", "选择乙");
  await a.press("发送");
  await a.waitFor("复制回复");
  expect(payload(a, "send").model).toBe("beta");
  await a.press("新聊天");
  await a.type("消息", "应用默认配置");
  await a.press("发送");
  await a.waitUntil(() => sent(a, "send").length === 2);
  expect(payload(a, "send").model).toBeUndefined();
  expect(payload(a, "send").effort).toBeUndefined();
});

test("系统听写文字先进入草稿，不自动发送", async () => {
  const a = await launch();
  await a.press("新聊天");
  await a.type("消息", "摘要");
  await a.press("语音输入");
  await a.type("听写结果", "测试一段话");
  await a.press("插入草稿");
  expect(a.value("消息")).toContain("测试一段话");
  expect(a.value("消息")).toContain("摘要");
  expect(a.shows("分享聊天")).toBe(false);
});

test("桌面端可从入口打开本机网页", async () => {
  const a = await launch();
  await a.press("打开桌面应用");
  await a.press("打开网页版");
  expect(a.openedUrls()).toEqual(["http://127.0.0.1:49168/"]);
});

test("Web 启动已配置桌面程序时不传可执行路径", async () => {
  const a = await launch({
    platform: "web",
    network: {
      ["POST " + endpoint + "info"]: { body: info },
      ["POST " + endpoint + "desktop"]: { body: { opened: true } },
    },
  });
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
  await a.press("项目聊天");
  expect(a.shows("label:Native Shell")).toBe(false);
});

test("只读导入历史，再确认创建分支后才发送", async () => {
  const a = await connected(answer, undefined, {
    ["POST " + endpoint + "list"]: { body: { sessions: [{ sessionId: "original", title: "旧会话" }] } },
    ["POST " + endpoint + "load"]: { body: { messages: [{ role: "user", text: "原始记录" }] } },
    ["POST " + endpoint + "prepare"]: (req) => {
      const body = JSON.parse(req.body ?? "{}");
      return body.allowFork
        ? { body: { ...choices, sessionId: "session-a" } }
        : { status: 409, body: { code: "PERI_FORK_REQUIRED", error: "需确认" } };
    },
  });
  await a.press("更多");
  await a.press("Peri 会话");
  await a.press("旧会话");
  await a.waitFor("原始记录");
  expect(payload(a, "load")).toMatchObject({ sessionId: "original" });
  expect(sent(a, "prepare")).toHaveLength(0);
  await a.type("消息", "继续旧话题");
  await a.press("发送");
  await a.waitFor("仅查看历史");
  await a.press("仅查看历史");
  expect(a.value("消息")).toBe("继续旧话题");
  expect(sent(a, "send")).toHaveLength(0);
  await a.press("发送");
  await a.waitFor("创建分支并继续");
  await a.press("创建分支并继续");
  await a.waitFor("复制回复");
  expect(payload(a, "prepare")).toMatchObject({ sessionId: "original", allowFork: true });
  expect(sent(a, "send")).toHaveLength(1);
  expect(payload(a, "send")).toMatchObject({ sessionId: "session-a", text: "继续旧话题" });
});

test("恢复失败输入前要确认是否覆盖新草稿", async () => {
  const a = await connected({ status: 502, body: { error: "暂时不可用" } });
  await a.type("消息", "失败消息");
  await a.press("发送");
  await a.waitFor("恢复输入");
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
  await a.press("上传文件或图片");
  await a.type("消息", "尚在准备");
  await a.press("发送");
  await a.waitUntil(() => sent(a, "prepare").length === 1);
  await a.press("private.txt");
  await a.wait(1300);
  expect(sent(a, "send")).toHaveLength(0);
  expect(a.value("消息")).toBe("尚在准备");
});

test("损坏的存储不会触发以示例覆盖", async () => {
  const key = "peri.nsh.demo.v1";
  const a = await launch({ storage: { [key]: "{" } });
  await a.waitFor("导出未读取的记录");
  expect(a.storage()[key]).toBe("{");
  await a.press("重试存储");
  expect(a.storage()[key]).toBe("{");
  await a.press("关闭");
  expect(a.shows("查看本地数据")).toBe(true);
});

test("备份不需要连接模型或读取桌面配对码", async () => {
  const a = await launch();
  await a.press("个人设置");
  await a.press("本地数据");
  expect(a.shows("备份当前工作区")).toBe(true);
  expect(a.requests()).toHaveLength(0);
});

test("项目重命名后回到正确的项目和草稿", async () => {
  const a = await launch();
  await a.press("项目选项");
  await a.press("项目设置");
  await a.type("项目名称", " 桌面版");
  await a.press("保存更改");
  expect(a.texts().join(" ")).toContain("桌面版");
  expect(a.shows("编辑消息")).toBe(true);
  await a.press("聊天");
  await a.press("工作");
  expect(a.shows("编辑消息")).toBe(true);
});

test("重开本机工作区先确认连接，不保存密钥或自动联网", async () => {
  const a = await connected();
  await a.type("消息", "上次的草稿");
  await a.wait(300);
  const b = await launch({ storage: a.storage() });
  await b.waitFor("连接本机 Peri");
  expect(b.value("桌面配对码")).toBe("");
  expect(b.requests().length).toBe(0);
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

test("关掉模型选择后不会因迟到的请求重新出现分支确认", async () => {
  const a = await connected(answer, undefined, {
    ["POST " + endpoint + "prepare"]: {
      status: 409,
      body: { code: "PERI_FORK_REQUIRED", error: "需要确认" },
      delay: 1000,
    },
  });
  await a.press("选择模型");
  await a.waitUntil(() => sent(a, "prepare").length === 1);
  await a.press("关闭");
  await a.wait(1200);
  expect(a.shows("创建分支并继续")).toBe(false);
  expect(sent(a, "send")).toHaveLength(0);
});

test("再次导入不会覆盖本地失败消息，允许保留或将原消息存档", async () => {
  const a = await connected({ status: 502, body: { error: "暂时不可用" } }, undefined, {
    ["POST " + endpoint + "list"]: { body: { sessions: [{ sessionId: "session-a", title: "旧会话" }] } },
    ["POST " + endpoint + "load"]: { body: { messages: [{ role: "user", text: "原始记录" }] } },
  });
  await a.press("更多");
  await a.press("Peri 会话");
  await a.press("旧会话");
  await a.waitFor("原始记录");
  await a.type("消息", "失败消息");
  await a.press("发送");
  await a.waitFor("恢复输入");
  await a.wait(500);
  expect(a.storage()["peri.nsh.acp.v1:" + info.cwd]).toContain("失败消息");
  await a.press("更多");
  await a.press("Peri 会话");
  await a.press("label:旧会话 >> nth=0");
  await a.waitFor("备份到归档并更新");
  await a.press("备份到归档并更新");
  await a.waitFor("原始记录");
  await a.wait(500);
  expect(a.storage()["peri.nsh.acp.v1:" + info.cwd]).toContain("失败消息");
  const records = JSON.parse(a.storage()["peri.nsh.acp.v1:" + info.cwd]).threads;
  expect(records.length).toBe(2);
  expect(records[0].sessionId).toBe("session-a");
  expect(records[1].archived).toBe(true);
  expect(records[1].sessionId).toBe(undefined);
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
  await a.waitFor("仅允许这一次");
  await a.press("拒绝本次请求");
  await a.waitFor("正文");
  expect(a.value("正文")).toBe("认真写的笔记");
});

test("窄屏侧栏中的快捷键不会发出隐藏的草稿", async () => {
  const a = await launch({ width: 390, height: 844 });
  await a.press("聊天");
  await a.type("消息", "窄屏消息");
  await a.press("打开侧栏");
  await a.keyboard.press("mod+enter");
  await a.wait(500);
  expect(a.shows("停止生成")).toBe(false);
  expect(a.value("消息")).toBe("窄屏消息");
});

test("存储异常时不能用快捷键打开示例", async () => {
  const a = await launch({ storage: { ["peri.nsh.demo.v1"]: "{" } });
  await a.waitFor("导出未读取的记录");
  await a.press("关闭");
  await a.keyboard.press("mod+k");
  expect(a.shows("搜索内容")).toBe(false);
});

test("生成中关闭可恢复附件和模型", async () => {
  const a = await launch();
  await a.press("聊天");
  await a.press("添加附件");
  await a.press("粘贴文字");
  await a.type("名称", "报告");
  await a.type("正文", "第一次报告");
  await a.press("保存来源");
  await a.press("选择模型");
  await a.press("Peri Local");
  await a.press("确定");
  await a.type("消息", "中途退出");
  await a.press("发送");
  await a.waitFor("停止生成");
  await a.setLifecycle("background");
  const b = await launch({ storage: a.storage() });
  await b.press("中途退出");
  expect(b.shows("恢复输入")).toBe(true);
  await b.press("恢复输入");
  expect(b.shows("报告")).toBe(true);
  expect(b.shows("Peri Local")).toBe(true);
  expect(b.value("消息")).toBe("中途退出");
});

test("真实工作区解析失败时保留原数据备份入口", async () => {
  const key = "POST " + endpoint;
  const a = await launch({
    storage: { ["peri.nsh.acp.v1:" + info.cwd]: "{" },
    network: {
      [key + "info"]: { body: info },
      [key + "list"]: { body: { sessions: [] } },
    },
  });
  await a.press("Peri 连接");
  await a.type("桌面配对码", testCode);
  await a.press("连接本机 Peri");
  await a.wait(1000);
  expect(a.shows("导出未读取的记录")).toBe(true);
});

test("仅设置模型的新草稿也需要确认替换", async () => {
  const a = await connected({ status: 502, body: { error: "暂时不可用" } });
  await a.type("消息", "失败消息");
  await a.press("发送");
  await a.waitFor("恢复输入");
  await a.press("选择模型");
  await a.waitFor("Beta");
  await a.press("Beta");
  await a.press("确定");
  await a.press("恢复输入");
  expect(a.shows("保留现有草稿")).toBe(true);
});

test("跨项目预览模型不会复用已经释放的空会话", async () => {
  let seq = 0;
  const a = await connected(answer, undefined, {
    ["POST " + endpoint + "prepare"]: (req) => {
      if (JSON.parse(req.body ?? "{}").sessionId)
        return { status: 409, body: { code: "PERI_SCOPE", error: "空会话已经释放" } };
      return { body: { ...choices, sessionId: "new-" + ++seq } };
    },
  });
  await a.press("选择模型");
  await a.waitFor("Beta");
  await a.press("关闭");
  await a.press("新建项目 >> nth=0");
  await a.type("项目名称", "新分组");
  await a.press("创建项目");
  await a.press("选择模型");
  await a.waitFor("Beta");
  await a.press("关闭");
  await a.press("聊天");
  await a.type("消息", "个人提问");
  await a.press("发送");
  await a.waitFor("复制回复");
  expect(sent(a, "prepare")).toHaveLength(3);
  expect(payload(a, "send").sessionId).toBe("new-3");
});

test("插件预检失败后重新发送，不会引用已释放的空会话", async () => {
  const a = await connected({ body: started + frame({ type: "error", error: "插件不可用" }) });
  await a.type("消息", "请重试");
  await a.press("发送");
  await a.waitFor("恢复输入");
  await a.press("恢复输入");
  await a.press("发送");
  await a.waitUntil(() => sent(a, "send").length === 2);
  expect(payload(a, "prepare").sessionId).toBe(undefined);
});

test("预览插件时传递准备好的会话标识", async () => {
  const a = await connected();
  await a.press("插件");
  await a.waitFor("统计插件");
  expect(payload(a, "plugins").sessionId).toBe("session-a");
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

test("插件按轮选择和修改安装配置分开，确认前不写入", async () => {
  const base = {
    id: "calc",
    name: "统计插件",
    enabled: true,
    nextEnabled: true,
    toggleSupported: true,
    version: "0.1",
  };
  const a = await connected(answer, undefined, {
    ["POST " + endpoint + "installations"]: {
      body: [
        { ...base, scope: "user" },
        { ...base, scope: "project" },
      ],
    },
    ["POST " + endpoint + "configurePlugin"]: { body: { id: "calc", scope: "project", enabled: false } },
  });
  await a.press("插件");
  await a.waitFor("统计插件");
  await a.press("统计插件");
  await a.press("管理已安装插件");
  await a.waitFor("统计插件 · 用户");
  expect(payload(a, "installations")).toMatchObject({ sessionId: "session-a" });
  await a.press("统计插件 · 用户");
  await a.press("保持不变");
  expect(sent(a, "configurePlugin")).toHaveLength(0);
  await a.press("统计插件 · 项目");
  await a.press("确认停用");
  await a.waitFor("返回本轮插件");
  expect(sent(a, "configurePlugin")).toHaveLength(1);
  expect(payload(a, "configurePlugin")).toMatchObject({
    sessionId: "session-a",
    id: "calc",
    scope: "project",
    enabled: false,
  });
  expect(a.texts().join(" ")).toContain("重载后停用");
  await a.press("返回本轮插件");
  await a.waitFor("完成 · 已选 1 个插件");
});

test("本地示例不接触插件配置，服务拒绝修改后不虚报成功", async () => {
  const example = await launch();
  await example.press("插件");
  expect(example.shows("管理已安装插件")).toBe(false);
  const a = await connected(answer, undefined, {
    ["POST " + endpoint + "installations"]: {
      body: [
        {
          id: "calc",
          name: "统计插件",
          scope: "local",
          enabled: true,
          nextEnabled: true,
          toggleSupported: true,
        },
      ],
    },
    ["POST " + endpoint + "configurePlugin"]: {
      status: 409,
      body: { error: "当前会话已切换", code: "PERI_SESSION" },
    },
  });
  await a.press("插件");
  await a.waitFor("统计插件");
  await a.press("管理已安装插件");
  await a.waitFor("统计插件 · 本地");
  await a.press("统计插件 · 本地");
  await a.press("确认停用");
  await a.waitFor("重新读取");
  expect(a.texts().join(" ")).toContain("当前会话已切换");
  expect(a.texts().join(" ")).not.toContain("已保存");
});
