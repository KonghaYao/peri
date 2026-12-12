export type Message = {
  role: "assistant" | "user";
  text: string;
  files?: string[];
  failed?: boolean;
  retry?: Draft;
  imported?: boolean;
};
export type Thread = {
  id: string;
  project: string;
  title: string;
  updated: number;
  messages: Message[];
  pendingInput?: Draft;
  localSnapshot?: boolean;
  sessionId?: string;
  pendingTasks?: number;
  archived?: boolean;
};
export type Source = {
  id: string;
  project: string;
  title: string;
  kind: "note" | "link" | "file" | "image";
  body: string;
  mime?: string;
};
export type Project = { id: string; title: string; instructions: string };
export type Draft = { text: string; sources: string[]; plugins: string[]; model?: string; effort?: string };
export type Workspace = {
  version: 1;
  projects: Project[];
  threads: Thread[];
  sources: Source[];
  drafts: Record<string, Draft>;
  project: string;
  profile: string;
  lastProject?: string;
};
export type Choice = { id: string; name: string };
export type Options = { models: Choice[]; efforts: Choice[]; model: string; effort: string };
export type Plugin = Choice & { description: string; enabled: boolean; version?: string; scope?: string };
export const emptyDraft = (): Draft => ({ text: "", sources: [], plugins: [] });
export const uid = () => crypto.randomUUID();
export const demoDraft =
  "https://github.com/KonghaYao/peri 请你使用 nsh 框架， https://nsh.dev/ 给 peri 做一个客户端，具有完整的截图上的所有功能，可以借鉴任何的开源代码，我想要你持续优化 6 个小时，完成第一个版本之后，进行 dogfood 模拟，然后优化所有的模块，";
const sample = [
  ["Greeting response", "hello", "你好！今天想先处理什么？", ""],
  [
    "Peri无头OAuth回调计划网",
    "peri 项目添加，你给我加一份 plan",
    "对，这应该作为 Peri 的**一等登录模式**支持，而且要覆盖本机和远端两种流程。\n\n1. 复制授权 URL。\n2. 在本地浏览器中授权。\n3. 在服务器上粘贴完整的回调 URL。",
    "super",
  ],
  ["Peri登录对接问题", "继续任务吧", "先验证远端终端的手动回调路径。", "super"],
  ["形式化数学贡献 plan", "如何设计一个可复核的数学研究流程？", "先独立验证引理，再合并证明。", "math"],
  [
    "连接 Sandbox方式",
    "peri-sandbox 和 peri-swarm mini 都有一个方便的方式给别人部署使用吗",
    "可以从单机部署和远端连接两条路径验证。",
    "super",
  ],
  [
    "架构审查报告",
    "good，进行修复，然后给我一个 patch 文件，我应用上去",
    "先确认受影响的模块和复现条件。",
    "super",
  ],
  ["测试修复计划", "继续修复 H01，检查结束后的终端状态。", "把最终状态和消息记录放在同一次观测里。", "super"],
  ["Greeting exchange", "hi", "Hi!", ""],
];
export function workspace(demo: boolean): Workspace {
  const fresh: Workspace = {
    version: 1,
    projects: [],
    threads: [],
    sources: [],
    drafts: {},
    project: "",
    profile: "本地用户",
  };
  if (!demo) return fresh;
  fresh.project = "super";
  fresh.profile = "Ki";
  fresh.projects = [
    { id: "math", title: "Math Agent", instructions: "" },
    { id: "super", title: "SuperAgent", instructions: "" },
  ];
  fresh.threads = sample.map(([title, user, reply, project], i) => ({
    id: "example-" + i,
    title,
    project,
    updated: new Date(2026, 11, [10, 9, 9, 8, 8, 8, 8, 7][i], 15 - i).getTime(),
    messages: [
      { role: "user", text: user },
      { role: "assistant", text: reply },
    ],
  }));
  fresh.drafts["p:super"] = { ...emptyDraft(), text: demoDraft };
  fresh.sources = [
    {
      id: "peri",
      project: "super",
      kind: "link",
      title: "Peri · GitHub",
      body: "https://github.com/KonghaYao/peri",
    },
    { id: "nsh", project: "super", kind: "link", title: "Native Shell", body: "https://nsh.dev/" },
  ];
  return fresh;
}
export const demoOptions: Options = {
  models: [
    { id: "astra", name: "GPT-6.3 Astra" },
    { id: "local", name: "Peri Local" },
  ],
  efforts: [
    { id: "standard", name: "Standard" },
    { id: "high", name: "High" },
    { id: "ultra", name: "Ultra" },
  ],
  model: "astra",
  effort: "ultra",
};
export const defaultOptions = (): Options => ({ models: [], efforts: [], model: "", effort: "" });
export const demoPlugins: Plugin[] = [
  { id: "summary", name: "摘要", description: "从本轮文本和来源提取开头段落", enabled: true },
  { id: "links", name: "链接索引", description: "汇总本轮文本里的网页地址", enabled: true },
  { id: "stats", name: "文本统计", description: "统计字数、行数和附件数", enabled: true },
];
export function preview(t: Thread) {
  const first = t.messages[0]?.text || t.messages[0]?.files?.join("、") || "";
  const rest = t.id === "example-1" ? " " + (t.messages[1]?.text ?? "") : "";
  return (first + rest).replace(/\s+/g, " ").trim() || "暂无内容";
}
export function dateLabel(n: number) {
  const d = new Date(n);
  return d.getMonth() + 1 + "月" + d.getDate() + "日";
}
export function markdown(t: Thread) {
  return [
    "# " + t.title,
    ...t.messages.map(
      (m) =>
        "## " +
        (m.role === "user" ? "我" : "Peri") +
        "\n\n" +
        [m.files?.length ? "附件 · " + m.files.join("、") : "", m.text].filter(Boolean).join("\n\n"),
    ),
  ].join("\n\n");
}
