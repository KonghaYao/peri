import { batch, signal } from "nsh";
import { api, post } from "./api";
import {
  activeThread,
  close,
  current,
  cursor,
  discover,
  epoch,
  histories,
  mergeHistory,
  navigate,
  remote,
  tell,
  threads,
  visit,
} from "./store";
import { resume } from "./turn";
import type { Message, SessionInfo } from "./domain";

type HistoryPage = { sessions: SessionInfo[]; nextCursor?: string };
export type History = {
  older?: string;
  newer?: string;
  sessionId: string;
  messages: Message[];
  status: string;
  turnId?: string;
  model?: string;
};
export const searchIntent = signal<{ id: string; query: string } | undefined>(undefined);

export async function readPage<T extends History>(
  method: "load" | "search", sessionId: string, params: object, controller: AbortController,
): Promise<T> {
  const timeout = setTimeout(() => controller.abort(), 30000);
  try {
    const res = await post(method, { sessionId, ...params }, controller.signal);
    const page = await res.json() as T;
    if (page.sessionId !== sessionId || !Array.isArray(page.messages)) throw Error("历史与所选会话不匹配");
    return page;
  } finally {
    clearTimeout(timeout);
  }
}

const loads = new Map<string, { controller: AbortController; task: Promise<boolean> }>();

export function leaveHistory(id: string, generation: number) {
  const key = generation + ":" + id;
  const load = loads.get(key);
  if (!load) return;
  loads.delete(key);
  load.controller.abort();
  if (generation === epoch() && histories()[id]?.loading) mergeHistory(id, { loading: false });
}

// Share requests inside a single workspace. Never overlay a live stream with
// a stale response, even when two servers use the same session identifier.
export async function loadHistory(id: string, force = false): Promise<boolean> {
  if (activeThread() === id) return false;
  const generation = epoch(), key = generation + ":" + id;
  const running = loads.get(key);
  if (running) return running.task;
  const cached = histories()[id];
  // Periodically fold locally appended turns into a fresh server page.
  if (!force && cached?.loaded && cached.messages.length < 128) return true;
  const controller = new AbortController();
  const valid = () => generation === epoch() && activeThread() !== id && threads().some((t) => t.id === id);
  if (!valid()) return false;
  mergeHistory(id, { loading: true, loaded: false, error: "" });
  const owns = () => loads.get(key)?.controller === controller;
  const task = (async () => {
    try {
      const result = await readPage<History>("load", id, {}, controller);
      if (!owns() || !valid()) return false;
      const pending = result.status === "in_progress" || result.status === "requires_action";
      if (pending && !result.turnId) throw Error("缺少活动回合标识，请重新读取历史");
      const blocked = pending && !!activeThread();
      mergeHistory(id, {
        messages: result.messages,
        older: result.older,
        model: result.model,
        loaded: !pending,
        loading: false,
        error: blocked ? "请先结束当前回合，再重试恢复此会话" : "",
      });
      if (pending && !blocked && current() === id) void resume(id, result.turnId!);
      return !pending;
    } catch (e) {
      if (owns() && valid()) mergeHistory(id, { loading: false, loaded: false, error: e instanceof Error ? e.message : String(e) });
      return false;
    } finally {
      if (owns()) loads.delete(key);
    }
  })();
  loads.set(key, { controller, task });
  return task;
}

export function openThread(id: string, query = "") {
  const target = threads().find((t) => t.id === id);
  if (!target) return tell("找不到这个 Peri 会话");
  if (target.dot) {
    current.set(id);
    close();
  } else navigate(target.project, id);
  const page = visit();
  void loadHistory(id, true).then(() => {
    if (query && current() === id && visit() === page) searchIntent.set({ id, query });
  });
}

export const openHistorySession = openThread;

let refresh = 0;
export async function refreshSessions(more = false) {
  const generation = epoch(), sequence = ++refresh;
  const result = await api<HistoryPage>("list", more ? { cursor: cursor() } : {});
  if (sequence !== refresh || generation !== epoch()) return;
  const items = more ? remote().slice() : [];
  const seen = new Set(items.map((t) => t.sessionId));
  for (const t of result.sessions) {
    if (seen.has(t.sessionId)) continue;
    items.push(t);
    seen.add(t.sessionId);
  }
  batch(() => {
    discover(items);
    remote.set(items);
    cursor.set(result.nextCursor || "");
  });
}
