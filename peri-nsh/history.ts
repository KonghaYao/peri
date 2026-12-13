import { api } from "./api";
import {
  activeThread,
  close,
  current,
  cursor,
  data,
  dotSession,
  histories,
  linkSession,
  mergeHistory,
  navigate,
  remote,
  tell,
  threads,
} from "./store";
import type { Message, SessionInfo } from "./domain";

type HistoryPage = { sessions: SessionInfo[]; nextCursor?: string };
const loads = new Map<string, Promise<boolean>>();

// Every open is a fresh read. The bridge serializes ACP work, so a read while
// another turn runs would only return 409; leave the state retryable instead.
export async function loadHistory(id: string, force = false): Promise<boolean> {
  const running = loads.get(id);
  if (running) return running;
  if (activeThread()) {
    if (activeThread() === id) return true;
    mergeHistory(id, { loading: false, error: "Peri 正在处理其他回合，结束后再读取历史" });
    return false;
  }
  const state = histories()[id];
  if (!force && state?.loaded) return true;
  mergeHistory(id, { loading: true, error: "" });
  const task = (async () => {
    try {
      const result = await api<{ messages: Message[] }>("load", { sessionId: id });
      mergeHistory(id, { messages: result.messages, loaded: true, loading: false, error: "" });
      return true;
    } catch (e) {
      mergeHistory(id, {
        loading: false,
        error: e instanceof Error ? e.message : String(e),
      });
      return false;
    } finally {
      loads.delete(id);
    }
  })();
  loads.set(id, task);
  return task;
}

export function openThread(id: string) {
  const target = threads().find((t) => t.id === id);
  if (!target) {
    tell("找不到这个 Peri 会话");
    return;
  }
  // dot is a standalone view, not a project chat.
  if (target.dot || dotSession() === id) {
    current.set(id);
    close();
    void loadHistory(id, true);
    return;
  }
  navigate(target.project, id);
  void loadHistory(id, true);
}

// Sessions are discovered through Peri. Choosing one only records local
// ownership, then the conversation itself is read from `/api/load`.
export function openHistorySession(id: string) {
  const target = threads().find((t) => t.id === id);
  if (!target) {
    tell("找不到这个 Peri 会话");
    return;
  }
  if (target.dot || dotSession() === id) {
    openThread(id);
    return;
  }
  const project = target.project || data().project || data().projects[0]?.id || "";
  if (!target.project && project) linkSession(id, project);
  openThread(id);
}

export async function refreshSessions(more = false) {
  const result = await api<HistoryPage>("list", more ? { cursor: cursor() } : {});
  const items = more ? remote().slice() : [];
  const seen = new Set(items.map((t) => t.sessionId));
  for (const t of result.sessions)
    if (!seen.has(t.sessionId)) {
      items.push(t);
      seen.add(t.sessionId);
    }
  remote.set(items);
  cursor.set(result.nextCursor || "");
}
