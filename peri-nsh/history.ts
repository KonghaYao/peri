import { batch } from "nsh";
import { api } from "./api";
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
} from "./store";
import { resume } from "./turn";
import type { Message, SessionInfo } from "./domain";

type HistoryPage = { sessions: SessionInfo[]; nextCursor?: string };
type History = {
  sessionId: string;
  messages: Message[];
  status: string;
  turnId?: string;
  model?: string;
};
const loads = new Map<string, Promise<boolean>>();

// Share requests inside a single workspace. Never overlay a live stream with
// a stale response, even when two servers use the same session identifier.
export async function loadHistory(id: string, force = false): Promise<boolean> {
  if (activeThread() === id) return false;
  const generation = epoch(), key = generation + ":" + id;
  const running = loads.get(key);
  if (running) return running;
  if (!force && histories()[id]?.loaded) return true;
  const valid = () => generation === epoch() && activeThread() !== id && threads().some((t) => t.id === id);
  if (!valid()) return false;
  mergeHistory(id, { loading: true, loaded: false, error: "" });
  const task = (async () => {
    try {
      const result = await api<History>("load", { sessionId: id });
      if (!valid()) return false;
      if (result.sessionId !== id || !Array.isArray(result.messages)) throw Error("历史与所选会话不匹配");
      const pending = result.status === "in_progress" || result.status === "requires_action";
      if (pending && !result.turnId) throw Error("缺少活动回合标识，请重新读取历史");
      const blocked = pending && !!activeThread();
      mergeHistory(id, {
        messages: result.messages,
        model: result.model,
        loaded: !pending,
        loading: false,
        error: blocked ? "请先结束当前回合，再重试恢复此会话" : "",
      });
      if (pending && !blocked && current() === id) void resume(id, result.turnId!);
      return !pending;
    } catch (e) {
      if (valid()) mergeHistory(id, { loading: false, loaded: false, error: e instanceof Error ? e.message : String(e) });
      return false;
    } finally {
      loads.delete(key);
    }
  })();
  loads.set(key, task);
  return task;
}

export function openThread(id: string) {
  const target = threads().find((t) => t.id === id);
  if (!target) return tell("找不到这个 Peri 会话");
  if (target.dot) {
    current.set(id);
    close();
  } else navigate(target.project, id);
  void loadHistory(id, true);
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
