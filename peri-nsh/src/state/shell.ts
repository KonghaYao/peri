import { signal, windowSize } from "nsh";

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
export const sourceId = signal("");
export const toast = signal("");
export const addToDraft = signal(true);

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
