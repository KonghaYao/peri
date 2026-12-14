import { post } from "../client/api";
import { type Message, markdown } from "../domain";
import { thread, chats } from "../state/sessions";
import { histories, project, sources } from "../state/workspace";

// Release the deadline on completion, including dismissals and changed queries.
async function panelRequest<T>(
  method: "contains" | "export",
  body: { sessionId: string; query?: string },
  signal: AbortSignal,
) {
  const deadline = new AbortController();
  const timer = setTimeout(() => deadline.abort(), method === "export" ? 60000 : 30000);
  try {
    const response = await post(method, body, AbortSignal.any([signal, deadline.signal]));
    return (await response.json()) as T;
  } finally {
    clearTimeout(timer);
  }
}

export type SearchFailure = { sessionId: string; error: unknown };

// Keep backend work bounded even if the workspace has hundreds of visited sessions.
export async function searchBodies(
  ids: string[],
  query: string,
  signal: AbortSignal,
  found: (id: string) => void,
) {
  let next = 0;
  const failed: SearchFailure[] = [];
  async function worker() {
    while (!signal.aborted && next < ids.length) {
      const sessionId = ids[next++];
      try {
        const result = await panelRequest<{ sessionId: string; matched: boolean }>(
          "contains", { sessionId, query }, signal,
        );
        if (result.sessionId !== sessionId || typeof result.matched !== "boolean")
          throw Error("搜索结果与所选会话不匹配");
        if (!signal.aborted && result.matched) found(sessionId);
      } catch (error) {
        if (!signal.aborted) failed.push({ sessionId, error });
      }
    }
  }
  await Promise.all([worker(), worker()]);
  return failed;
}

export async function shared(signal: AbortSignal) {
  const t = thread();
  if (t) {
    const state = histories()[t.id];
    // A complete local transcript includes attachment names and unsynced failures.
    const complete = state && !state.older && !state.loading;
    if (complete && ((state.loaded && !state.error) || t.messages.at(-1)?.failed)) return markdown(t);
    const result = await panelRequest<{ sessionId: string; messages: Message[] }>(
      "export", { sessionId: t.id }, signal,
    );
    if (
      result.sessionId !== t.id || !Array.isArray(result.messages) ||
      !result.messages.every((m) => m && (m.role === "user" || m.role === "assistant") && typeof m.text === "string")
    )
      throw Error("导出内容与所选会话不匹配");
    // A failed delivery may exist only on this client. A lost receipt, on
    // the other hand, can already have a durable opener with the same id.
    const failure = t.messages.at(-1);
    if (failure?.failed && state?.error) {
      const input = t.messages.at(-2);
      const saved = result.messages.filter(m => failure.turnId && m.turnId === failure.turnId);
      if (failure.retry && input?.role === "user" && !saved.some(m => m.role === "user"))
        result.messages.push(input);
      if (!saved.some(m => m.role === "assistant" && m.failed)) result.messages.push(failure);
    }
    // The full transcript belongs only to this share preview, never the history cache.
    return markdown({ ...t, messages: result.messages });
  }
  return [
    "# " + (project()?.title || "Peri"),
    ...chats().map((t) => "• " + t.title),
    ...sources().map((s) => (s.kind === "link" ? "• " + s.title + " " + s.body : "• " + s.title)),
  ].join("\n\n");
}
