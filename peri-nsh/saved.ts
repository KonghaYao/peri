import process from "process";
import { platform } from "nsh";
import { writeFile, mkdir } from "fs/promises";
import {
  workspace,
  type Draft,
  type Project,
  type Source,
  type Workspace,
} from "./domain";

// A bad local record must never be replaced by a fresh workspace just because it failed to decode.
export const locationKey = "peri.nsh.mini.port";
export const workspaceKey = (path: string) => "peri.nsh.mini:" + path;
const text = (s: unknown): s is string => typeof s === "string";
const strings = (a: unknown) => Array.isArray(a) && a.every(text);
const defined = (s: unknown) => text(s) && !!s.trim();
const optionalText = (s: unknown) => s === undefined || text(s);
const object = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v);
function validDraft(d: Draft) {
  const retry = d?.unconfirmed;
  return text(d?.text) && strings(d.sources) && optionalText(d.model)
    && (retry === undefined || (object(retry) && text(retry.turnId) && /^[a-zA-Z0-9_-]{1,128}$/.test(retry.turnId)
      && text(retry.digest) && /^[a-f0-9]{64}$/.test(retry.digest)));
}
function cleanDraft(d: Draft) {
  const retry = d.unconfirmed;
  return {
    text: d.text,
    sources: [...d.sources],
    ...(text(d.model) ? { model: d.model } : {}),
    ...(retry && { unconfirmed: { turnId: retry.turnId, digest: retry.digest } }),
  };
}
function validProject(p: Project) {
  return defined(p?.id) && defined(p.title) && text(p.instructions);
}
function validSource(s: Source) {
  return (
    defined(s?.id) &&
    defined(s.title) &&
    text(s.project) &&
    text(s.body) &&
    ["link", "note", "file"].includes(s.kind)
  );
}
function validDrafts(drafts: unknown) {
  return object(drafts) && Object.values(drafts).every((d) => validDraft(d as Draft));
}
function requireUnique(rows: { id: string }[], message: string) {
  if (new Set(rows.map((r) => r.id)).size !== rows.length) throw Error(message);
}
// Every field not named here is presentation or history from an older record.
function cleanWorkspace(w: Workspace): Workspace {
  return {
    version: 2,
    projects: w.projects.map((p) => ({ id: p.id, title: p.title, instructions: p.instructions })),
    sources: w.sources.map((s) => ({
      id: s.id,
      project: s.project,
      title: s.title,
      kind: s.kind,
      body: s.body,
      ...(text(s.mime) ? { mime: s.mime } : {}),
    })),
    drafts: Object.fromEntries(Object.entries(w.drafts).map(([key, d]) => [key, cleanDraft(d)])),
    ...(w.queued && Object.keys(w.queued).length ? {
      queued: Object.fromEntries(
        Object.entries(w.queued).map(([key, d]) => [key, cleanDraft(d)]),
      ),
    } : {}),
    project: w.project,
    profile: w.profile,
    sessions: Object.fromEntries(
      Object.entries(w.sessions).map(([id, s]) => [
        id,
        {
          project: s.project,
          ...(typeof s.archived === "boolean" ? { archived: s.archived } : {}),
          ...(Number.isSafeInteger(s.position) && s.position! >= 0 ? { position: s.position } : {}),
        },
      ]),
    ),
    ...(text(w.lastProject) ? { lastProject: w.lastProject } : {}),
    ...(typeof w.collapsed === "boolean" ? { collapsed: w.collapsed } : {}),
    ...(Number.isInteger(w.sidebarWidth) && w.sidebarWidth! >= 224 && w.sidebarWidth! <= 440
      ? { sidebarWidth: w.sidebarWidth }
      : {}),
  };
}
export const snapshot = (w: Workspace) => JSON.stringify(cleanWorkspace(w));
export function readWorkspace(raw: string | null): Workspace {
  if (raw === null) return workspace();
  const w = JSON.parse(raw) as Workspace;
  if (
    !object(w) ||
    w.version !== 2 ||
    !Array.isArray(w.projects) ||
    !Array.isArray(w.sources) ||
    !validDrafts(w.drafts) ||
    (w.queued !== undefined && !validDrafts(w.queued)) ||
    !text(w.project) ||
    !defined(w.profile) ||
    !object(w.sessions) ||
    Object.entries(w.sessions).some(
      ([id, link]) =>
        !defined(id) ||
        !object(link) ||
        !text(link.project) ||
        (link.archived !== undefined && typeof link.archived !== "boolean"),
    ) ||
    w.projects.some((p) => !validProject(p)) ||
    w.sources.some((s) => !validSource(s))
  ) {
    throw Error("本地工作区记录无法识别，已保留原数据");
  }
  requireUnique(w.projects, "本地工作区存在重复记录");
  requireUnique(w.sources, "本地工作区存在重复记录");
  if (w.project && !w.projects.some((p) => p.id === w.project)) throw Error("上次使用的项目不存在");
  return cleanWorkspace(w);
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
