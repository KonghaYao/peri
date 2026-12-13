import { batch, cleanup, computed, effect, lifecycle, signal, Storage, untracked, windowSize } from "nsh";
import { locationKey, readWorkspace, snapshot, workspaceKey } from "./saved";
import process from "process";
import { openRecord, type WorkspaceRecord } from "./workspaceStorage";
import {
  emptyDraft,
  workspace,
  type Workspace,
  type Draft,
  type ToolTodo,
  type Usage,
  type SessionInfo,
  type Thread,
  type ThreadState,
  type ToolEntry,
} from "./domain";
export type Sheet =
  | ""
  | "manage"
  | "collect"
  | "profile"
  | "connect"
  | "search"
  | "project"
  | "settings"
  | "more"
  | "share"
  | "files"
  | "tools"
  | "add"
  | "model"
  | "options"
  | "source"
  | "note"
  | "desktop"
  | "archive"
  | "thread"
  | "help"
  | "delete"
  | "libraries"
  | "history"
  | "restore"
  | "storage";
export const compact = () => windowSize().width < 840;
export const phone = () => windowSize().width < 560;
export const drawer = signal(false);
export const panel = signal<Sheet>("");
export const tab = signal<"chats" | "sources">("chats");
export const current = signal("");
// The dot session id comes from the bridge config, never from local storage.
export type DotMapping = { dotSessionId?: string; dotUnavailable?: boolean };
export const dotSession = signal("");
export const dotUnavailable = signal(false);
export const dotLoading = signal(false);
export const dotActive = computed(() => !!dotSession() && current() === dotSession());
export const sourceId = signal("");
export const data = signal(workspace());
export const collapsed = computed(() => data().collapsed ?? false);
export const sidebarWidth = computed(() => data().sidebarWidth ?? 280);
export function setSidebarWidth(width: number) {
  if (!Number.isFinite(width)) return;
  const value = Math.max(224, Math.min(Math.round(width), 440));
  if (value !== sidebarWidth()) change({ sidebarWidth: value });
}
// The Mini session list and the loaded messages both live only in
// memory. Local storage keeps projects, sources, drafts and session ownership.
export const remote = signal<SessionInfo[]>([]);
export const cursor = signal("");
export const histories = signal<Record<string, ThreadState>>({});
export const allProjects = computed(() => data().projects);
const allSources = computed(() => data().sources);
export const group = computed(() => data().project);
export const project = computed(() => allProjects().find((p) => p.id === group()));
export const threads = computed(() => {
  const links = data().sessions;
  const states = histories();
  const dot = dotSession();
  const projects = new Set(allProjects().map((p) => p.id));
  // Local ownership is the only way a Peri session becomes visible. Unassigned
  // sessions and links to removed projects are dropped here, before any list or
  // selector derives from this projection; dot is owned by the bridge config.
  const owned = (id: string) => {
    const project = links[id]?.project;
    return !!project && projects.has(project);
  };
  const list: Thread[] = [];
  const seen = new Set<string>();
  for (const item of remote()) {
    const isDot = item.sessionId === dot;
    if (!isDot && !owned(item.sessionId)) continue;
    seen.add(item.sessionId);
    const state = states[item.sessionId];
    const link = links[item.sessionId];
    list.push({
      id: item.sessionId,
      sessionId: item.sessionId,
      project: isDot ? "" : (link?.project ?? ""),
      archived: link?.archived,
      title: item.title || state?.title || "会话 " + item.sessionId,
      updated: Date.parse(item.updatedAt || "") || state?.updated || 0,
      messages: state?.messages ?? [],
      loading: state?.loading,
      error: state?.error ?? "",
      dot: isDot,
    });
  }
  for (const [id, state] of Object.entries(states)) {
    if (seen.has(id)) continue;
    const isDot = id === dot;
    if (!isDot && !owned(id)) continue;
    const link = links[id];
    list.push({
      id,
      sessionId: id,
      project: isDot ? "" : (link?.project ?? ""),
      archived: link?.archived,
      title: state.title || "新会话",
      updated: state.updated || 0,
      messages: state.messages,
      loading: state.loading,
      error: state.error ?? "",
      dot: isDot,
    });
  }
  // The dot session is reachable before its first history load.
  if (dot && !list.some((t) => t.id === dot)) {
    const state = states[dot];
    list.push({
      id: dot,
      sessionId: dot,
      project: "",
      title: state?.title || "dot",
      updated: state?.updated || 0,
      messages: state?.messages ?? [],
      loading: state?.loading,
      error: state?.error ?? "",
      dot: true,
    });
  }
  return list;
});
export const thread = computed(() => threads().find((t) => t.id === current()));
// The workbench has no personal chat mode: only threads kept in a project are reachable.
export const recents = computed(() =>
  threads()
    .filter((t) => !t.archived && !!t.project && !t.dot)
    .sort((a, b) => b.updated - a.updated),
);
// The recents list is chronological. A manual order applies only within its project.
export const sidebarThreads = computed(() => {
  const grouped = new Map<string, Thread[]>();
  const links = data().sessions;
  for (const t of recents()) {
    const rows = grouped.get(t.project) ?? [];
    rows.push(t);
    grouped.set(t.project, rows);
  }
  for (const rows of grouped.values())
    rows.sort((a, b) => (links[a.id].position ?? rows.length) - (links[b.id].position ?? rows.length));
  return grouped;
});
export function moveSidebarProject(id: string, before?: string) {
  const item = allProjects().find((p) => p.id === id);
  if (!item || before === id) return;
  const projects = allProjects().filter((p) => p.id !== id);
  const index = before === undefined ? projects.length : projects.findIndex((p) => p.id === before);
  if (index < 0) return;
  projects.splice(index, 0, item);
  change({ projects });
  void flush();
}
export function moveSidebarThread(id: string, projectId: string, before?: string) {
  if (before === id || !allProjects().some((p) => p.id === projectId)) return;
  if (!recents().some((t) => t.id === id)) return;
  if (activeThread() === id || busy()) return tell("请先结束当前操作");
  if (data().sessions[id].project !== projectId && data().queued?.["t:" + id])
    return tell("请先取回待发消息，再移动会话");
  const ids = (sidebarThreads().get(projectId) ?? [])
    .map((t) => t.id)
    .filter((t) => t !== id);
  const index = before === undefined ? ids.length : ids.indexOf(before);
  if (index < 0) return;
  ids.splice(index, 0, id);
  batch(() => {
    linkSession(id, projectId);
    const sessions = { ...data().sessions };
    ids.forEach((item, position) => (sessions[item] = { ...sessions[item], position }));
    change({ sessions });
  });
  void flush();
}
export const chats = computed(() => recents().filter((t) => t.project === group()));
export const sources = computed(() => data().sources.filter((s) => s.project === group()));
// The dot draft is keyed by name, not by session id, so no dot identity reaches
// the local workspace snapshot.
export const draftKey = () => (dotActive() ? "dot" : current() ? "t:" + current() : "p:" + group());
export const draft = computed(() => data().drafts[draftKey()] ?? emptyDraft());
export const queued = computed(() => data().queued?.[draftKey()]);
// Text edits leave the references on the draft unchanged. Select them before
// deriving any arrays so each keystroke only invalidates the text input.
const fileIds = computed(() => draft().sources);
export function attachedSources(files: string[]) {
  if (!files.length) return [];
  const ids = new Set(files);
  return allSources().filter((s) => ids.has(s.id) && s.project === sourceGroup());
}
export const attached = computed(() => attachedSources(fileIds()));
export const sourceGroup = () => (dotActive() ? "" : group());
export const model = computed(() => current() ? histories()[current()]?.model || "" : draft().model || "");
export function setModel(id: string) {
  if (current() || busy()) return;
  edit({ model: id.trim() || undefined });
}
export const toast = signal("");
export const ready = signal(false);
export const unreadable = signal<string | null>(null);
export const busy = signal(false);
export const streaming = signal("");
export const liveTools = signal<ToolEntry[]>([]);
export const liveStartedAt = signal(0);
export const liveThought = signal("");
export const livePlan = signal<ToolTodo[]>([]);
export const liveUsage = signal<Usage | undefined>(undefined);
export const miniMode = signal<"managed" | "external" | "">("");
export const status = signal("");
export const activeThread = signal("");
export const desktopAvailable = signal(false);
export const pairing = signal("");
export const port = signal("49168");
export const cwd = signal("");
export const instance = signal("");
export const addToDraft = signal(true);
export const epoch = signal(0);
export const storageError = signal("");
let timer: ReturnType<typeof setTimeout>;
export function tell(s: string) {
  clearTimeout(timer);
  toast.set(s);
  timer = setTimeout(() => toast.set(""), 3800);
}
export function fail(e: unknown) {
  tell(e instanceof Error ? e.message : String(e));
}
// An outstanding request belongs to one visit, even if the same dialog opens again.
const revision = signal(0);
export const visit = () => revision();
export function show(s: Sheet) {
  revision.update((n) => n + 1);
  drawer.set(false);
  panel.set(s);
}
export function adding(attach: boolean) {
  addToDraft.set(attach);
  show("add");
}
export function close() {
  show("");
}
export function navigate(id: string, t = "") {
  batch(() => {
    if (data().project !== id) change({ project: id, lastProject: id || null });
    current.set(t);
    tab.set("chats");
    close();
  });
}
export function toggleSide() {
  if (compact()) drawer.update((v) => !v);
  else change({ collapsed: !collapsed() });
}
export function mergeHistory(id: string, delta: Partial<ThreadState>) {
  histories.update((all) => {
    const old = all[id] ?? { messages: [] };
    const next = { ...all, [id]: { ...old, ...delta } };
    // Sidebar metadata outlives the message buffers. Only the reader and an
    // active background turn can still use their latest page.
    if (delta.messages) {
      for (const [other, state] of Object.entries(next)) {
        if (other !== id && other !== current() && other !== activeThread() && state.messages.length) {
          next[other] = { ...state, messages: [], older: undefined, loaded: false };
        }
      }
    }
    return next;
  });
}
export function updateHistory(id: string, fn: (old: ThreadState) => Partial<ThreadState>) {
  histories.update((all) => {
    const old = all[id] ?? { messages: [] };
    return { ...all, [id]: { ...old, ...fn(old) } };
  });
}
export function linkSession(id: string, projectId: string) {
  // dot stays outside project ownership, so its id never enters the snapshot.
  if (dotSession() === id) return;
  const old = data().sessions[id];
  if (old?.project === projectId) return;
  if (!allProjects().some((p) => p.id === projectId)) return;
  const drafts = { ...data().drafts };
  const key = "t:" + id, saved = drafts[key];
  if (saved) {
    const sources = saved.sources.filter((key) => data().sources.some((s) => s.id === key && s.project === projectId));
    drafts[key] = { ...saved, sources };
    if (sources.length !== saved.sources.length) tell("已移除原项目的附件，草稿文字已保留");
  }
  batch(() => {
    change({ sessions: { ...data().sessions, [id]: { project: projectId, archived: old?.archived } }, drafts });
    if (current() === id) navigate(projectId, id);
  });
}
export function archiveSession(id: string, archived: boolean) {
  if (dotSession() === id) return;
  const old = data().sessions[id];
  if (old?.archived === archived) return;
  change({ sessions: { ...data().sessions, [id]: { ...old, project: old?.project ?? "", archived } } });
}
export function unlinkSession(id: string) {
  if (dotSession() === id) return;
  const sessions = { ...data().sessions };
  // A local tombstone prevents a refresh from re-importing a forgotten session.
  if (allProjects().some((p) => p.id === "default")) sessions[id] = { project: "" };
  else delete sessions[id];
  change({ sessions });
}
// The bridge lists only sessions scoped to this workspace. Keep explicit local
// moves, archives and tombstones when discovering sessions from another device.
export function discover(items: SessionInfo[], mapping: DotMapping) {
  if (mapping.dotUnavailable) {
    dotUnavailable.set(true);
    tell("dot 配置暂不可用，已暂停自动导入会话，请稍后刷新");
    return;
  }
  if (typeof mapping.dotSessionId === "string") {
    dotSession.set(mapping.dotSessionId);
    dotUnavailable.set(false);
  }
  if (dotUnavailable()) return;
  const dot = dotSession();
  const includeDefault = allProjects().some((p) => p.id === "default");
  if (!includeDefault && !(dot && data().sessions[dot])) return;
  const sessions = { ...data().sessions };
  let changed = false;
  // Clear a project link left by an import before the mapping was readable.
  if (dot && sessions[dot]) {
    delete sessions[dot];
    changed = true;
  }
  if (includeDefault) {
    for (const { sessionId } of items) {
      if (!sessionId || sessionId === dot || sessions[sessionId]) continue;
      sessions[sessionId] = { project: "default" };
      changed = true;
    }
  }
  if (changed) change({ sessions });
}
let flushTimer: number | undefined;
let dirty = false;
let storeKey = "";
let record: WorkspaceRecord;
let writing = Promise.resolve(true);
let changedElsewhere = false;
export function flush(): Promise<boolean> {
  clearTimeout(flushTimer);
  if (!dirty || !ready()) return writing;
  dirty = false;
  const target = record,
    body = snapshot(data());
  writing = writing.then(async () => {
    try {
      if (changedElsewhere || !(await target.save(body))) {
        changedElsewhere = true;
        throw Error("其他窗口已修改数据。请先备份当前内容，再重新打开。");
      }
      storageError.set("");
      return true;
    } catch (e) {
      dirty = true;
      storageError.set("尚未保存 · " + String(e));
      return false;
    }
  });
  return writing;
}
export function observe() {
  cleanup(
    Storage.on("change", (e) => {
      if (!ready() || (e.key !== null && e.key !== storeKey) || record.raw === e.value) return;
      changedElsewhere = true;
      storageError.set("另一个窗口已修改此工作区。请备份当前内容并重新打开。");
    }),
  );
  effect(() => {
    if (lifecycle() !== "active") untracked(() => void flush());
  });
}
export function change(delta: Partial<Workspace>) {
  data.update((d) => ({ ...d, ...delta }));
  dirty = true;
  clearTimeout(flushTimer);
  flushTimer = setTimeout(() => void flush(), 150);
}
export function edit(delta: Partial<Draft>) {
  change({ drafts: { ...data().drafts, [draftKey()]: { ...draft(), ...delta } } });
}
export function toggleDraftSource(id: string) {
  const old = draft().sources;
  edit({ sources: old.includes(id) ? old.filter((x) => x !== id) : [...old, id] });
}
export async function start() {
  const lastPort = await Storage.getItem(locationKey);
  if (lastPort && /^\d{1,5}$/.test(lastPort) && +lastPort > 0 && +lastPort <= 65535) port.set(lastPort);
}
export async function remember() {
  // Save only a hint. Opening the app never sends a pairing code or starts Peri.
  try {
    await Storage.setItem(locationKey, port());
  } catch (e) {
    tell("连接偏好未保存 · " + String(e));
  }
}
export async function switchWorkspace(path = "", expected = visit()) {
  if (activeThread()) throw Error("请先结束当前任务");
  const pending = flush();
  if (!(await pending)) throw Error("当前工作区未保存，无法切换");
  const key = workspaceKey(path);
  const target = await openRecord(key, Storage, process.dataDir);
  const raw = target.raw;
  if (expected !== visit() || activeThread()) return false;
  if (dirty || writing !== pending) throw Error("当前工作区已更改，请保存后重试");
  let saved: Workspace;
  try {
    saved = readWorkspace(raw);
  } catch (error) {
    unreadable.set(raw);
    throw error;
  }
  batch(() => {
    storeKey = key;
    record = target;
    changedElsewhere = false;
    storageError.set("");
    unreadable.set(null);
    cwd.set(path);
    data.set(saved);
    histories.set({});
    remote.set([]);
    cursor.set("");
    dotSession.set("");
    dotUnavailable.set(false);
    epoch.update((n) => n + 1);
    navigate(saved.project || saved.projects[0]?.id || "");
    ready.set(true);
    if (raw && snapshot(saved) !== raw) change({});
  });
  return true;
}
