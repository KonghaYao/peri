import { signal } from "nsh";
import { close, tell } from "../state/shell";
import { current, navigate } from "../state/workspace";
import { threads } from "../state/sessions";
import { loadHistory } from "./turn";

export const searchIntent = signal<{ id: string; query: string } | undefined>(undefined);
export function openThread(id: string, query = "") {
  const target = threads().find((t) => t.id === id);
  if (!target) return tell("找不到这个 Peri 会话");
  if (target.dot) {
    current.set(id);
    close();
  } else navigate(target.project, id);
  // Consume the intent on navigation. A slow load must never overwrite a
  // newer query typed inside this same conversation.
  searchIntent.set(query ? { id, query } : undefined);
  void loadHistory(id, true);
}
