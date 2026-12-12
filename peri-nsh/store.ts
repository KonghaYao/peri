import { batch, cleanup, computed, effect, lifecycle, signal, Storage, untracked, windowSize } from "nsh";
import { locationKey, sampleKey, readWorkspace } from "./saved";
import {
  defaultOptions,
  demoOptions,
  demoPlugins,
  emptyDraft,
  workspace,
  type Workspace,
  type Draft,
  type Options,
  type Plugin,
} from "./domain";
export type Sheet =
  | ""
  | "pluginSettings"
  | "manage"
  | "collect"
  | "sync"
  | "profile"
  | "connect"
  | "search"
  | "project"
  | "settings"
  | "more"
  | "share"
  | "files"
  | "plugins"
  | "add"
  | "model"
  | "options"
  | "source"
  | "note"
  | "voice"
  | "desktop"
  | "archive"
  | "thread"
  | "dot"
  | "help"
  | "delete"
  | "libraries"
  | "history"
  | "fork"
  | "restore"
  | "storage";
export const compact = () => windowSize().width < 840;
export const phone = () => windowSize().width < 560;
export const collapsed = signal(false);
export const drawer = signal(false);
export const panel = signal<Sheet>("");
export const work = signal(true);
export const tab = signal<"chats" | "sources">("chats");
export const current = signal("");
export const sourceId = signal("");
export const demo = signal(true);
export const data = signal(workspace(true));
export const hostOptions = signal<Record<string, Options>>({});
export const plugins = signal<Plugin[]>(demoPlugins);
const allThreads = computed(() => data().threads);
const allSources = computed(() => data().sources);
export const allProjects = computed(() => data().projects);
export const group = computed(() => data().project);
export const project = computed(() => allProjects().find((p) => p.id === group()));
export const thread = computed(() => allThreads().find((t) => t.id === current()));
export const recents = computed(() =>
  allThreads()
    .filter((t) => !t.archived)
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
export const sources = computed(() => allSources().filter((s) => s.project === group()));
export const draftKey = () => (current() ? "t:" + current() : work() ? "p:" + group() : "new");
export const draft = computed(() => data().drafts[draftKey()] ?? emptyDraft());
// Text edits leave the references on the draft unchanged. Select them before
// deriving any arrays so each keystroke only invalidates the text input.
const fileIds = computed(() => draft().sources);
export const selectedPluginIds = computed(() => draft().plugins);
const preferredModel = computed(() => draft().model);
const preferredEffort = computed(() => draft().effort);
export const attached = computed(() => {
  if (!fileIds().length) return [];
  const ids = new Set(fileIds());
  return allSources().filter((s) => ids.has(s.id));
});
export const options = computed(() => {
  const defaults = hostOptions()[draftKey()] ?? (demo() ? demoOptions : defaultOptions());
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
export function navigate(id: string, mode: boolean, t = "") {
  batch(() => {
    if (data().project !== id)
      change({ project: id, lastProject: id || data().project || data().lastProject });
    current.set(t);
    work.set(mode);
    tab.set("chats");
    lastError.set("");
    close();
  });
}
export function openThread(id: string) {
  const t = data().threads.find((t) => t.id === id);
  if (t) navigate(t.project, !!t.project, t.id);
}
export function newChat() {
  navigate("", false);
}
export function goWork() {
  const id =
    data().project || data().projects.find((p) => p.id === data().lastProject)?.id || data().projects[0]?.id;
  if (id) navigate(id, true);
  else show("project");
}
export function toggleSide() {
  if (compact()) drawer.update((v) => !v);
  else collapsed.update((v) => !v);
}
let flushTimer: number | undefined;
let dirty = false;
let storeKey = sampleKey;
let previous: string | null = null;
let writing = Promise.resolve(true);
let changedElsewhere = false;
export function flush(): Promise<boolean> {
  clearTimeout(flushTimer);
  if (!dirty || !ready()) return writing;
  dirty = false;
  const key = storeKey,
    snapshot = JSON.stringify(data());
  writing = writing.then(async () => {
    try {
      if (changedElsewhere || (await Storage.getItem(key)) !== previous) {
        changedElsewhere = true;
        throw Error("其他窗口已修改数据。请先备份当前内容，再重新打开。");
      }
      await Storage.setItem(key, snapshot);
      previous = snapshot;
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
export function toggleEntry(field: "plugins" | "sources", id: string) {
  const old = draft()[field];
  edit({ [field]: old.includes(id) ? old.filter((x) => x !== id) : [...old, id] });
}
export async function start() {
  const lastPort = await Storage.getItem(locationKey);
  await switchWorkspace(true);
  if (lastPort && /^\d{1,5}$/.test(lastPort) && +lastPort > 0 && +lastPort <= 65535) {
    port.set(lastPort);
    show("connect");
  }
}
export async function remember(sample: boolean) {
  // Save only a hint. Opening the app never sends a pairing code or starts Peri.
  try {
    await Storage.setItem(locationKey, sample ? "" : port());
  } catch (e) {
    tell("连接偏好未保存 · " + String(e));
  }
}
export async function switchWorkspace(sample: boolean, path = "", expected = visit()) {
  if (activeThread()) throw Error("请先结束当前任务");
  if (!(await flush())) throw Error("当前工作区未保存，无法切换");
  const key = sample ? sampleKey : "peri.nsh.acp.v1:" + path;
  const raw = await Storage.getItem(key);
  if (expected !== visit()) return false;
  let saved: Workspace;
  try {
    saved = readWorkspace(raw, sample);
  } catch (e) {
    if (!sample) unreadable.set(raw);
    throw e;
  }
  unreadable.set(null);
  batch(() => {
    storeKey = key;
    previous = raw;
    changedElsewhere = false;
    storageError.set("");
    demo.set(sample);
    cwd.set(path);
    data.set(saved);
    epoch.update((n) => n + 1);
    hostOptions.set({});
    plugins.set(sample ? demoPlugins : []);
    if (sample) {
      pairing.set("");
      instance.set("");
    }
    navigate(saved.project, !!saved.project);
    ready.set(true);
  });
  return true;
}
