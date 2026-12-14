import { batch, cleanup, computed, effect, lifecycle, signal, Storage, untracked } from "nsh";
import { readWorkspace, snapshot, workspaceKey } from "../storage/snapshot";
import process from "process";
import { openRecord, type WorkspaceRecord } from "../storage/record";
import { workspace, type Workspace, type SessionInfo, type ThreadState } from "../domain";
import { close, compact, drawer, tab, visit } from "./shell";
import { cwd } from "./connection";

export const current = signal("");
// The dot session id comes from the bridge config, never from local storage.
export type DotMapping = { dotSessionId?: string; dotUnavailable?: boolean };
export const dotSession = signal("");
export const dotUnavailable = signal(false);
export const dotLoading = signal(false);
export const dotActive = computed(() => !!dotSession() && current() === dotSession());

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
export const group = computed(() => data().project);
export const project = computed(() => allProjects().find((p) => p.id === group()));
export const sources = computed(() => data().sources.filter((s) => s.project === group()));

export const ready = signal(false);
export const unreadable = signal<string | null>(null);
export const busy = signal(false);
export const activeThread = signal("");
export const epoch = signal(0);
export const storageError = signal("");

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
