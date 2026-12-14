import { batch, computed } from "nsh";
import type { SessionInfo, Thread, ThreadState } from "../domain";
import {
  current,
  type DotMapping,
  dotSession,
  dotUnavailable,
  data,
  remote,
  histories,
  allProjects,
  group,
  busy,
  activeThread,
  navigate,
  flush,
  change,
} from "./workspace";
import { tell } from "./shell";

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
