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
export type Usage = { used: number; size: number };
export type Message = {
  turnId?: string;
  role: "assistant" | "user";
  text: string;
  files?: string[];
  tools?: ToolEntry[];
  failed?: boolean;
  retry?: Draft;
  thought?: string;
  plan?: ToolTodo[];
  usage?: Usage;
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
  kind: "note" | "link" | "file";
  body: string;
  mime?: string;
};
export type Project = { id: string; title: string; instructions: string };
export type Draft = {
  text: string;
  sources: string[];
  model?: string;
  unconfirmed?: { turnId: string; digest: string };
};
export type SessionLink = { project: string; archived?: boolean; position?: number };
export type SessionInfo = { sessionId: string; title: string; updatedAt?: string };
export type ThreadState = {
  older?: string;
  title?: string;
  messages: Message[];
  model?: string;
  loaded?: boolean;
  loading?: boolean;
  error?: string;
  updated?: number;
};
// Local persistence holds no conversation text, tool entries or titles.
// `sessions` is only the session-to-project ownership map.
export type Workspace = {
  version: 2;
  projects: Project[];
  sources: Source[];
  drafts: Record<string, Draft>;
  queued?: Record<string, Draft>;
  project: string;
  profile: string;
  sessions: Record<string, SessionLink>;
  lastProject?: string | null;
  sidebarWidth?: number;
  collapsed?: boolean;
};
export const emptyDraft = (): Draft => ({ text: "", sources: [] });
export const uid = () => crypto.randomUUID();
export function workspace(): Workspace {
  return {
    version: 2,
    projects: [{ id: "default", title: "我的项目", instructions: "" }],
    sources: [],
    drafts: {},
    project: "default",
    profile: "本地用户",
    sessions: {},
  };
}
export function preview(t: { id: string; messages?: Message[]; loading?: boolean; error?: string }) {
  const messages = t.messages ?? [];
  const first = messages[0]?.text || messages[0]?.files?.join("、") || "";
  return (
    first.replace(/\s+/g, " ").trim() ||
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
