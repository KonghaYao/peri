import process from "process";
import { platform } from "nsh";
import { writeFile, mkdir } from "fs/promises";
import {
  workspace,
  type Draft,
  type Project,
  type SessionLink,
  type Source,
  type Workspace,
} from "./domain";

// A bad local record must never be replaced by a fresh workspace just because it failed to decode.
export const locationKey = "peri.nsh.last.v1";
// Demo mode is gone; its snapshot only holds sample chats and has no reader.
export const demoKey = "peri.nsh.demo.v1";
const text = (s: unknown): s is string => typeof s === "string";
const strings = (a: unknown) => Array.isArray(a) && a.every(text);
const defined = (s: unknown) => text(s) && !!s.trim();
const optionalText = (s: unknown) => s === undefined || text(s);
const object = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v);
// Compare parsed records without depending on key order, so a readable v2
// record is left untouched unless normalizing it actually drops something.
function equivalent(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (Array.isArray(a) || Array.isArray(b))
    return (
      Array.isArray(a) &&
      Array.isArray(b) &&
      a.length === b.length &&
      a.every((value, index) => equivalent(value, b[index]))
    );
  if (!object(a) || !object(b)) return false;
  const keys = Object.keys(a);
  return (
    keys.length === Object.keys(b).length &&
    keys.every((key) => Object.prototype.hasOwnProperty.call(b, key) && equivalent(a[key], b[key]))
  );
}
// `lastProject` is only a hint, so a broken value becomes "none" instead of
// making an otherwise readable workspace fail on the next launch.
const lastProject = (v: unknown): string | null | undefined => (v === undefined ? undefined : text(v) ? v : null);
function validDraft(d: Draft) {
  return (
    text(d?.text) &&
    strings(d.sources) &&
    strings(d.plugins) &&
    optionalText(d.model) &&
    optionalText(d.effort)
  );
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
    ["link", "note", "image", "file"].includes(s.kind)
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
    drafts: Object.fromEntries(
      Object.entries(w.drafts).map(([key, d]) => [
        key,
        {
          text: d.text,
          sources: [...d.sources],
          plugins: [...d.plugins],
          ...(text(d.model) ? { model: d.model } : {}),
          ...(text(d.effort) ? { effort: d.effort } : {}),
        },
      ]),
    ),
    project: w.project,
    profile: w.profile,
    sessions: Object.fromEntries(
      Object.entries(w.sessions).map(([id, s]) => [
        id,
        { project: s.project, ...(s.archived !== undefined ? { archived: s.archived } : {}) },
      ]),
    ),
    ...(w.lastProject !== undefined ? { lastProject: w.lastProject } : {}),
  };
}
export const snapshot = (w: Workspace) => JSON.stringify(cleanWorkspace(w));
type OldThread = {
  id?: string;
  project?: string;
  sessionId?: string;
  archived?: boolean;
  pendingInput?: Draft;
};
type OldWorkspace = {
  version?: number;
  projects?: Project[];
  sources?: Source[];
  drafts?: Record<string, Draft>;
  threads?: OldThread[];
  project?: string;
  profile?: string;
  sessions?: unknown;
  lastProject?: unknown;
};
// History fields are intentionally dropped. Drafts and project ownership are
// moved to the keys the current model reads so a schema change cannot lose them.
function migrate(w: OldWorkspace): Workspace {
  if (
    !Array.isArray(w.projects) ||
    !Array.isArray(w.sources) ||
    !validDrafts(w.drafts) ||
    !Array.isArray(w.threads) ||
    !text(w.project) ||
    !defined(w.profile) ||
    w.projects.some((p) => !validProject(p)) ||
    w.sources.some((s) => !validSource(s))
  ) {
    throw Error("本地工作区记录无法识别，已保留原数据");
  }
  const drafts = { ...(w.drafts as Record<string, Draft>) };
  const sessions: Record<string, SessionLink> = {};
  for (const thread of w.threads) {
    if (
      !object(thread) ||
      !defined(thread.id) ||
      !text(thread.project) ||
      (thread.sessionId !== undefined && !text(thread.sessionId)) ||
      (thread.archived !== undefined && typeof thread.archived !== "boolean") ||
      (thread.pendingInput !== undefined && !validDraft(thread.pendingInput))
    ) {
      throw Error("本地工作区记录无法识别，已保留原数据");
    }
    const project = thread.project || "";
    const oldKey = "t:" + thread.id;
    const savedDraft = drafts[oldKey];
    if (thread.sessionId) {
      const current = sessions[thread.sessionId];
      if (!current) sessions[thread.sessionId] = { project, ...(thread.archived ? { archived: true } : {}) };
      else {
        if (!current.project && project) current.project = project;
        if (thread.archived) current.archived = true;
      }
      const key = "t:" + thread.sessionId;
      if (thread.pendingInput) {
        // A crash can leave both a saved draft and the submitted snapshot. Keep
        // the submitted snapshot reachable and park the other draft for export.
        const existing = drafts[key];
        if (existing && existing !== thread.pendingInput) {
          const parked = "t:recovered:" + thread.id;
          if (!drafts[parked]) drafts[parked] = existing;
        }
        drafts[key] = thread.pendingInput;
      } else if (savedDraft && !drafts[key]) {
        drafts[key] = savedDraft;
        if (oldKey !== key) delete drafts[oldKey];
      }
    } else if (savedDraft || thread.pendingInput) {
      // A sessionless thread has no Peri identity to attach a draft to. Reuse
      // the project draft only when free; otherwise keep the old key for export.
      const key = project ? "p:" + project : "";
      if (thread.pendingInput && key) {
        const existing = drafts[key];
        if (existing && existing !== thread.pendingInput) {
          const parked = "t:recovered:" + thread.id;
          if (!drafts[parked]) drafts[parked] = existing;
        }
        drafts[key] = thread.pendingInput;
      } else if (savedDraft && key && !drafts[key]) {
        drafts[key] = savedDraft;
        if (oldKey !== key) delete drafts[oldKey];
      } else if (thread.pendingInput) {
        const parked = "t:recovered:" + thread.id;
        if (!drafts[parked]) drafts[parked] = thread.pendingInput;
      }
    }
  }
  requireUnique(w.projects, "本地工作区存在重复记录");
  requireUnique(w.sources, "本地工作区存在重复记录");
  if (w.project && !w.projects.some((p) => p.id === w.project)) throw Error("上次使用的项目不存在");
  // A broken hint must not turn the migrated record into one the next read rejects.
  const hint = lastProject(w.lastProject);
  return cleanWorkspace({
    version: 2,
    projects: w.projects,
    sources: w.sources,
    drafts,
    project: w.project,
    profile: w.profile as string,
    sessions,
    ...(hint !== undefined ? { lastProject: hint } : {}),
  });
}
export function readWorkspace(raw: string | null): { workspace: Workspace; migrated: boolean } {
  if (raw === null) return { workspace: workspace(), migrated: false };
  const parsed: unknown = JSON.parse(raw);
  const w = parsed as OldWorkspace;
  if (w?.version === 1) {
    const next = migrate(w);
    return { workspace: next, migrated: true };
  }
  if (
    !object(w) ||
    w.version !== 2 ||
    !Array.isArray(w.projects) ||
    !Array.isArray(w.sources) ||
    !validDrafts(w.drafts) ||
    !text(w.project) ||
    !defined(w.profile) ||
    !object(w.sessions) ||
    Object.entries(w.sessions).some(
      ([id, link]) =>
        !defined(id) ||
        !object(link) ||
        !text((link as SessionLink).project) ||
        ((link as SessionLink).archived !== undefined && typeof (link as SessionLink).archived !== "boolean"),
    ) ||
    w.projects.some((p) => !validProject(p)) ||
    w.sources.some((s) => !validSource(s))
  ) {
    throw Error("本地工作区记录无法识别，已保留原数据");
  }
  requireUnique(w.projects, "本地工作区存在重复记录");
  requireUnique(w.sources, "本地工作区存在重复记录");
  if (w.project && !w.projects.some((p) => p.id === w.project)) throw Error("上次使用的项目不存在");
  const next = cleanWorkspace({ ...(w as unknown as Workspace), lastProject: lastProject(w.lastProject) });
  // Rules out unknown fields and history left by an intermediate build.
  return { workspace: next, migrated: !equivalent(parsed, next) };
}
// A location hint normally holds a port. Older builds could leave a workspace
// snapshot here; migrate it, but leave anything unreadable untouched.
export function readLast(raw: string | null): Workspace | null {
  if (raw === null || /^\d{1,5}$/.test(raw)) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (!object(parsed)) return null;
  try {
    if ((parsed as OldWorkspace).version === 1) return migrate(parsed as OldWorkspace);
    if ((parsed as OldWorkspace).version === 2) return readWorkspace(raw).workspace;
  } catch {
    return null;
  }
  return null;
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
