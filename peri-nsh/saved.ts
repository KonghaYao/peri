import process from "process";
import { platform, Storage } from "nsh";
import { writeFile, mkdir } from "fs/promises";
import { workspace, type Draft, type Source, type Workspace } from "./domain";

// A bad local record must never be replaced by a fresh example just because it failed to decode.
export const sampleKey = "peri.nsh.demo.v1";
export const locationKey = "peri.nsh.last.v1";
const text = (s: unknown): s is string => typeof s === "string";
const strings = (a: unknown) => Array.isArray(a) && a.every(text);
const defined = (s: unknown) => text(s) && !!s.trim();
const optionalText = (s: unknown) => s === undefined || text(s);
function validDraft(d: Draft) {
  return (
    text(d?.text) &&
    strings(d.sources) &&
    strings(d.plugins) &&
    optionalText(d.model) &&
    optionalText(d.effort)
  );
}
export function readWorkspace(raw: string | null, sample: boolean): Workspace {
  if (raw === null) return workspace(sample);
  const w: Workspace = JSON.parse(raw);
  if (
    w?.version !== 1 ||
    !Array.isArray(w.threads) ||
    !Array.isArray(w.projects) ||
    !Array.isArray(w.sources) ||
    !w.drafts ||
    typeof w.drafts !== "object" ||
    Array.isArray(w.drafts) ||
    !text(w.project) ||
    !defined(w.profile) ||
    w.threads.some(
      (t) =>
        !defined(t?.id) ||
        !text(t.title) ||
        !text(t.project) ||
        !Number.isFinite(t.updated) ||
        !optionalText(t.sessionId) ||
        (t.pendingInput !== undefined && !validDraft(t.pendingInput)) ||
        !Array.isArray(t.messages) ||
        t.messages.some(
          (m) =>
            (m.retry !== undefined && !validDraft(m.retry)) ||
            !text(m?.text) ||
            !["assistant", "user"].includes(m.role) ||
            (m.files !== undefined && !strings(m.files)),
        ),
    ) ||
    w.projects.some((p) => !defined(p?.id) || !defined(p.title) || !text(p.instructions)) ||
    w.sources.some(
      (s) =>
        !defined(s?.id) ||
        !defined(s.title) ||
        !text(s.project) ||
        !text(s.body) ||
        !["link", "note", "image", "file"].includes(s.kind),
    ) ||
    Object.values(w.drafts).some((d) => !validDraft(d))
  ) {
    throw Error("本地工作区记录无法识别，已保留原数据");
  }
  for (const values of [w.threads, w.sources, w.projects]) {
    if (new Set(values.map((r) => r.id)).size !== values.length) throw Error("本地工作区存在重复记录");
  }
  if (w.project && !w.projects.some((p) => p.id === w.project)) throw Error("上次使用的项目不存在");
  // A crash between dispatch and the terminal event leaves a recoverable draft.
  // The provider may have completed the request. Never replay it automatically.
  for (const thread of w.threads) {
    if (!thread.pendingInput) continue;
    thread.messages.push({
      role: "assistant",
      failed: true,
      retry: thread.pendingInput,
      text: "上次生成时客户端中断。请先核对 Peri 历史，确认需要后再恢复输入。",
    });
    delete thread.pendingInput;
  }
  return w;
}
export function checkSources(next: Source[]) {
  if (new TextEncoder().encode(JSON.stringify(next)).length > 3 * 1024 * 1024)
    throw Error("本地资料超过 3 MiB，请先清理不再使用的资料");
}
type DownloadHost = {
  document?: { createElement: (s: string) => { href: string; download: string; click: () => void } };
};
export async function exportText(text: string, format: "md" | "json") {
  const dom = (globalThis as unknown as DownloadHost).document;
  const file = "Peri-" + Date.now() + "." + format;
  if (platform.os === "web" && dom) {
    const link = dom.createElement("a");
    const type = format === "json" ? "application/json" : "text/markdown";
    const u = URL.createObjectURL(new Blob([text], { type: type + ";charset=utf-8" }));
    link.href = u;
    link.download = file;
    link.click();
    setTimeout(() => URL.revokeObjectURL(u), 2000);
    return "已请求下载 " + file;
  }
  // On desktops NSH gives the app its own data directory. Never choose the Peri workspace
  // as an export destination, where a future task could inadvertently include the export.
  if (!process.dataDir) throw Error("当前平台没有应用数据目录，可复制文字保存");
  const folder = process.dataDir + "/exports";
  await mkdir(folder, { recursive: true, mode: 0o700 });
  const loc = folder + "/" + file;
  await writeFile(loc, text);
  return "已保存到 " + loc;
}
export async function originalSample() {
  return (await Storage.getItem(sampleKey)) || "";
}
