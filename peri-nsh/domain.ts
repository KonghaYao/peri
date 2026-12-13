export type ToolStatus = "pending" | "in_progress" | "completed" | "failed" | "cancelled";
export type ToolChange = { path: string; added: number; removed: number; oldLines?: number; newLines?: number };
export type ToolTodo = { content: string; status: string; activeForm?: string };
export type ToolEntry = {
  id: string;
  name: string;
  title?: string;
  kind?: string;
  status: ToolStatus;
  rawInput?: unknown;
  inputTruncated?: boolean;
  output?: string;
  outputTruncated?: boolean;
  isError?: boolean;
  images?: number;
  imagesOmitted?: number;
  changes?: ToolChange[];
  todos?: ToolTodo[];
  locations?: { path: string; line?: number }[];
  executionStatus?: string;
  exitCode?: number;
  outputRef?: string;
  executionOutputTruncated?: boolean;
  taskId?: string;
  startedAt?: number;
  durationMs?: number;
};
export type Message = {
  role: "assistant" | "user";
  text: string;
  files?: string[];
  tools?: ToolEntry[];
  failed?: boolean;
  retry?: Draft;
  imported?: boolean;
};
// The session id is the thread identity. Messages live in memory only; a
// Thread is a projection of Peri's session list plus local ownership.
export type Thread = {
  id: string;
  project: string;
  title: string;
  updated: number;
  messages: Message[];
  sessionId: string;
  pendingTasks?: number;
  archived?: boolean;
  loading?: boolean;
  error?: string;
  // dot is a standalone session owned by the bridge config, not a local link.
  dot?: boolean;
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
export type SessionLink = { project: string; archived?: boolean };
export type SessionInfo = { sessionId: string; title: string; updatedAt?: string };
// True while a prepared session has not produced its first accepted frame.
// Kept in memory so a retry can ask Peri for a fresh session.
export type ThreadState = {
  title?: string;
  messages: Message[];
  loaded?: boolean;
  loading?: boolean;
  error?: string;
  updated?: number;
  pendingTasks?: number;
};
// Local persistence holds no conversation text, tool entries or titles.
// `sessions` is only the session-to-project ownership map.
export type Workspace = {
  version: 2;
  projects: Project[];
  sources: Source[];
  drafts: Record<string, Draft>;
  project: string;
  profile: string;
  sessions: Record<string, SessionLink>;
  lastProject?: string | null;
};
export type Choice = { id: string; name: string };
export type Options = { models: Choice[]; efforts: Choice[]; model: string; effort: string };

// Read-only projection of Peri's `mcp/list`; the host bounds every text field
// and list. Values are displayed as received, including URLs and nulls.
// `inputSchema`/`mimeType` 是向前兼容的可选字段：当前宿主投影不含它们，
// 新宿主补上后界面无需再改类型。
export type McpTool = { name: string; description?: string | null; inputSchema?: unknown };
export type McpResource = {
  uri: string;
  name?: string | null;
  description?: string | null;
  mimeType?: string | null;
};
export type McpSubscriptions = {
  resources: string[];
  toolsListChanged?: boolean;
  promptsListChanged?: boolean;
  resourcesListChanged?: boolean;
};
export type McpRegistry = { registry: string; name: string; version: string };
export type McpControl = { restart: boolean; stop: boolean; unavailableReason?: string | null };
export type McpServer = {
  name: string;
  transport: string;
  connectionStatus: string;
  oauthStatus: string;
  activeFlowId?: string | null;
  toolsCount: number;
  tools?: McpTool[];
  resourcesCount: number;
  resources?: McpResource[];
  subscriptions?: McpSubscriptions | null;
  version?: string | null;
  connectedAt?: string | null;
  protocolVersion?: string | null;
  errorSummary?: string | null;
  url?: string | null;
  registry?: McpRegistry | null;
  control?: McpControl;
};
export const emptyDraft = (): Draft => ({ text: "", sources: [], plugins: [] });
export const uid = () => crypto.randomUUID();
export const previewDraft =
  "https://github.com/KonghaYao/peri 请你使用 nsh 框架， https://nsh.dev/ 给 peri 做一个客户端，具有完整的截图上的所有功能，可以借鉴任何的开源代码，我想要你持续优化 6 个小时，完成第一个版本之后，进行 dogfood 模拟，然后优化所有的模块，";
const previewSample = [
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
export function workspace(): Workspace {
  return {
    version: 2,
    projects: [],
    sources: [],
    drafts: {},
    project: "",
    profile: "本地用户",
    sessions: {},
  };
}
// Static material for the unconnected welcome card. Never saved or sent to Peri.
export function previewWorkspace() {
  const fresh = {
    project: "super",
    profile: "Ki",
    projects: [
      { id: "math", title: "Math Agent", instructions: "" },
      { id: "super", title: "SuperAgent", instructions: "" },
    ],
    threads: previewSample.map(([title, user, reply, project], i) => ({
      id: "example-" + i,
      title,
      project,
      updated: new Date(2026, 11, [10, 9, 9, 8, 8, 8, 8, 7][i], 15 - i).getTime(),
      messages: [
        { role: "user", text: user },
        { role: "assistant", text: reply },
      ] as Message[],
    })),
    drafts: {} as Record<string, Draft>,
    sources: [
      {
        id: "peri",
        project: "super",
        kind: "link",
        title: "Peri · GitHub",
        body: "https://github.com/KonghaYao/peri",
      },
      { id: "nsh", project: "super", kind: "link", title: "Native Shell", body: "https://nsh.dev/" },
    ] as Source[],
  };
  fresh.drafts["p:super"] = { ...emptyDraft(), text: previewDraft };
  return fresh;
}
export const defaultOptions = (): Options => ({ models: [], efforts: [], model: "", effort: "" });
export function preview(t: { id: string; messages?: Message[]; loading?: boolean; error?: string }) {
  const messages = t.messages ?? [];
  const first = messages[0]?.text || messages[0]?.files?.join("、") || "";
  const rest = t.id === "example-1" ? " " + (messages[1]?.text ?? "") : "";
  return (
    (first + rest).replace(/\s+/g, " ").trim() ||
    (t.loading ? "正在从 Peri 读取历史…" : t.error ? "历史读取失败" : "从 Peri 读取历史")
  );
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
