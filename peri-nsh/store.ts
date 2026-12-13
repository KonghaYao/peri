import { batch, cleanup, computed, effect, lifecycle, signal, Storage, untracked, windowSize } from "nsh";
import { demoKey, locationKey, readLast, readWorkspace, snapshot } from "./saved";
import {
  defaultOptions,
  emptyDraft,
  workspace,
  type Workspace,
  type Draft,
  type Options,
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
  | "mcp"
  | "add"
  | "model"
  | "options"
  | "source"
  | "note"
  | "voice"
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
export const collapsed = signal(false);
export const drawer = signal(false);
export const panel = signal<Sheet>("");
export const tab = signal<"chats" | "sources">("chats");
export const current = signal("");
// The dot session id comes from the bridge config, never from local storage.
export const dotSession = signal("");
export const dotLoading = signal(false);
export const dotActive = computed(() => !!dotSession() && current() === dotSession());
export const sourceId = signal("");
export const data = signal(workspace());
export const hostOptions = signal<Record<string, Options>>({});
// Peri's `session/list` projection and the loaded messages both live only in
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
      title: item.title,
      updated: Date.parse(item.updatedAt || "") || state?.updated || 0,
      messages: state?.messages ?? [],
      loading: state?.loading,
      error: state?.error ?? "",
      pendingTasks: state?.pendingTasks,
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
      pendingTasks: state.pendingTasks,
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
      pendingTasks: state?.pendingTasks,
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
// Index sidebar previews once per thread list. Draft changes must not refilter the
// full history once for every visible project.
export const previews = computed(() => {
  const grouped = new Map<string, ReturnType<typeof recents>>();
  for (const t of recents()) {
    if (!t.project) continue;
    let top = grouped.get(t.project);
    if (!top) {
      top = [];
      grouped.set(t.project, top);
    }
    if (top.length < 6) top.push(t);
  }
  return grouped;
});
export const chats = computed(() => recents().filter((t) => t.project === group()));
export const sources = computed(() => data().sources.filter((s) => s.project === group()));
// The dot draft is keyed by name, not by session id, so no dot identity reaches
// the local workspace snapshot.
export const draftKey = () => (dotActive() ? "dot" : current() ? "t:" + current() : "p:" + group());
export const draft = computed(() => data().drafts[draftKey()] ?? emptyDraft());
// Text edits leave the references on the draft unchanged. Select them before
// deriving any arrays so each keystroke only invalidates the text input.
const fileIds = computed(() => draft().sources);
const preferredModel = computed(() => draft().model);
const preferredEffort = computed(() => draft().effort);
export const attached = computed(() => {
  if (!fileIds().length) return [];
  const ids = new Set(fileIds());
  return allSources().filter((s) => ids.has(s.id));
});
export const options = computed(() => {
  const defaults = hostOptions()[draftKey()] ?? defaultOptions();
  return {
    ...defaults,
    model: preferredModel() || defaults.model,
    effort: preferredEffort() || defaults.effort,
  };
});
export const toast = signal("");
export const ready = signal(false);
export const unreadable = signal<string | null>(null);
export const busy = signal(false);
export const streaming = signal("");
export const liveTools = signal<ToolEntry[]>([]);
export const status = signal("");
export const activeThread = signal("");
export const lastError = signal("");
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
let revision = 0;
export const visit = () => revision;
export function show(s: Sheet) {
  revision++;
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
    if (data().project !== id)
      change({ project: id, lastProject: id || data().project || data().lastProject });
    current.set(t);
    tab.set("chats");
    lastError.set("");
    close();
  });
}
export function toggleSide() {
  if (compact()) drawer.update((v) => !v);
  else collapsed.update((v) => !v);
}
export function mergeHistory(id: string, delta: Partial<ThreadState>) {
  histories.update((all) => {
    const old = all[id] ?? { messages: [] };
    return { ...all, [id]: { ...old, ...delta } };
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
  change({ sessions: { ...data().sessions, [id]: { ...old, project: projectId } } });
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
  delete sessions[id];
  change({ sessions });
}
// A prepared empty session can be replaced when a retry gets a new identity.
export function moveThread(from: string, to: string) {
  if (!from || from === to) return;
  const sessions = { ...data().sessions };
  if (sessions[from]) {
    sessions[to] = sessions[to] ?? sessions[from];
    delete sessions[from];
  }
  const drafts = { ...data().drafts };
  const previous = drafts["t:" + from];
  if (previous && !drafts["t:" + to]) {
    drafts["t:" + to] = previous;
    delete drafts["t:" + from];
  }
  histories.update((all) => {
    const old = all[from];
    if (!old) return all;
    const next = { ...all };
    if (!next[to]) next[to] = { ...old, messages: [...old.messages] };
    delete next[from];
    return next;
  });
  if (current() === from) current.set(to);
  if (activeThread() === from) activeThread.set(to);
  if (dotSession() === from) dotSession.set(to);
  change({ sessions, drafts });
}
let flushTimer: number | undefined;
let dirty = false;
let storeKey = "";
let previous: string | null = null;
let writing = Promise.resolve(true);
let changedElsewhere = false;
// A migrated record must be written over the v1 snapshot once. This bypasses
// only the "someone else changed the file" guard for that first write.
let adopt = false;
export function flush(): Promise<boolean> {
  clearTimeout(flushTimer);
  if (!dirty || !ready()) return writing;
  dirty = false;
  const key = storeKey,
    body = snapshot(data());
  writing = writing.then(async () => {
    try {
      if (!adopt && (changedElsewhere || (await Storage.getItem(key)) !== previous)) {
        changedElsewhere = true;
        throw Error("其他窗口已修改数据。请先备份当前内容，再重新打开。");
      }
      await Storage.setItem(key, body);
      previous = body;
      adopt = false;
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
      if (e.key !== storeKey || previous === e.value || !ready()) return;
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
  if (!(await flush())) throw Error("当前工作区未保存，无法切换");
  const key = "peri.nsh.acp.v1:" + path;
  const raw = await Storage.getItem(key);
  const last = await Storage.getItem(locationKey);
  if (expected !== visit()) return false;
  const legacy = readLast(last);
  let read: ReturnType<typeof readWorkspace>;
  try {
    read = raw === null && legacy ? { workspace: legacy, migrated: true } : readWorkspace(raw);
  } catch (e) {
    unreadable.set(raw);
    throw e;
  }
  unreadable.set(null);
  const saved = read.workspace;
  let base = raw;
  let migrationError = "";
  let cleanupError = "";
  adopt = false;
  if (read.migrated) {
    if ((await Storage.getItem(key)) !== raw) throw Error("其他窗口已修改本地记录，请重新打开");
    const next = snapshot(saved);
    try {
      await Storage.setItem(key, next);
      base = next;
    } catch (e) {
      adopt = true;
      migrationError = "本地记录已升级，但尚未保存 · " + String(e);
    }
  }
  // The location key only keeps a port hint. A migrated snapshot there must
  // not leave its history behind, but a failed adoption keeps its only copy.
  if (legacy && (raw !== null || !adopt)) {
    try {
      await Storage.setItem(locationKey, "");
    } catch (e) {
      cleanupError = "旧位置记录未能清除 · " + String(e);
    }
  }
  try {
    await Storage.removeItem(demoKey);
  } catch (e) {
    cleanupError = cleanupError || "旧演示记录未能清除 · " + String(e);
  }
  batch(() => {
    storeKey = key;
    previous = base;
    changedElsewhere = false;
    storageError.set(migrationError || cleanupError);
    cwd.set(path);
    data.set(saved);
    histories.set({});
    remote.set([]);
    cursor.set("");
    epoch.update((n) => n + 1);
    hostOptions.set({});
    navigate(saved.project || saved.projects[0]?.id || "");
    ready.set(true);
  });
  return true;
}
