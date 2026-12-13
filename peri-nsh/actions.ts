import { checkSources } from "./saved";
import { post } from "./api";
import { Clipboard, Picker, openUrl } from "nsh";
import { type Message, type Thread, markdown, uid, type Source } from "./domain";
import {
  draftKey,
  epoch,
  visit,
  busy,
  activeThread,
  change,
  data,
  navigate,
  close,
  draft,
  edit,
  tell,
  fail,
  thread,
  histories,
  project,
  chats,
  sources,
  sourceId,
  flush,
  sourceGroup,
  toggleDraftSource,
  tab,
  archiveSession,
  linkSession,
  unlinkSession,
} from "./store";
export const selected = () => data().sources.find((s) => s.id === sourceId());
export function saveProject(title: string, instructions: string, create: boolean) {
  const name = title.trim();
  if (!name) return tell("请填写项目名");
  const id = create ? uid() : data().project;
  if (data().projects.some((p) => p.title === name && p.id !== id)) return tell("这个项目名已在使用");
  const next = { id, title: name, instructions: instructions.trim() };
  change({
    projects: create ? [...data().projects, next] : data().projects.map((p) => (p.id === id ? next : p)),
  });
  navigate(id);
  flush();
}
export function discardProject() {
  if (activeThread() || busy()) return tell("请先结束当前任务");
  const id = data().project;
  if (Object.entries(data().sessions).some(([key, s]) => s.project === id && data().queued?.["t:" + key]))
    return tell("请先取回项目中的待发消息");
  const drafts = { ...data().drafts };
  delete drafts["p:" + id];
  const next = data().projects.find((p) => p.id !== id)?.id ?? "";
  const sessions = Object.fromEntries(
    Object.entries(data().sessions).map(([session, link]) => [
      session,
      link.project === id ? { ...link, project: "" } : link,
    ]),
  );
  change({
    projects: data().projects.filter((p) => p.id !== id),
    sessions,
    sources: data().sources.map((s) => (s.project === id ? { ...s, project: "" } : s)),
    drafts,
  });
  navigate(next);
  tell("项目已移除，项目聊天不再显示，资料保留为未分组");
  flush();
}
export function updateThread(t: Thread, fields: Partial<Pick<Thread, "project" | "archived">>) {
  if (activeThread() === t.id) {
    tell("请先停止生成");
    return false;
  }
  if (fields.project !== undefined && fields.project !== t.project && data().queued?.["t:" + t.id]) {
    tell("请先取回待发消息，再移动会话");
    return false;
  }
  if (fields.project !== undefined) linkSession(t.id, fields.project);
  if (fields.archived !== undefined) archiveSession(t.id, fields.archived);
  close();
  flush();
  return true;
}
function reviseDrafts(id: string, replacement?: string) {
  return Object.fromEntries(
    Object.entries(data().drafts).map(([k, d]) => [
      k,
      d.sources.includes(id)
        ? {
            ...d,
            sources: replacement
              ? d.sources.map((x) => (x === id ? replacement : x))
              : d.sources.filter((x) => x !== id),
          }
        : d,
    ]),
  );
}
export function toggleSource(s: Source) {
  if (s.project !== sourceGroup()) {
    tell("请先将资料复制到当前项目");
    return false;
  }
  toggleDraftSource(s.id);
  return true;
}
const queuedSource = (id: string) => Object.values(data().queued ?? {}).some((d) => d.sources.includes(id));
export function saveSource(s: Source, attach: boolean) {
  if (queuedSource(s.id)) return tell("待发消息正在引用这份资料，请先取回消息");
  if (!s.title.trim() || !s.body.trim()) return tell("请填写名称和内容");
  if (s.kind === "link" && !validUrl(s.body)) return tell("请填写完整的 http 或 https 地址");
  if (attach && s.project !== sourceGroup()) return tell("资料与当前会话不属于同一项目");
  const next = { ...s, title: s.title.trim() };
  const old = data().sources.find((v) => v.id === s.id);
  // Keep editable drafts linked. A failed turn must never silently retry with revised content.
  if (old && (old.body !== next.body || old.title !== next.title)) next.id = uid();
  const items = [next, ...data().sources.filter((v) => v.id !== s.id)];
  try {
    checkSources(items);
  } catch (e) {
    fail(e);
    return;
  }
  change({ sources: items, drafts: next.id === s.id ? data().drafts : reviseDrafts(s.id, next.id) });
  if (attach && !draft().sources.includes(next.id)) toggleSource(next);
  close();
  tell(attach ? "已添加到消息" : "已保存到资料空间");
  flush();
}
export function collectSource(s: Source) {
  const group = project();
  if (!group || s.project === group.id) return;
  if (sources().some((v) => v.kind === s.kind && v.title === s.title && v.body === s.body))
    return tell("项目中已有这份资料");
  const items = [{ ...s, id: uid(), project: group.id }, ...data().sources];
  try {
    checkSources(items);
  } catch (e) {
    fail(e);
    return;
  }
  change({ sources: items });
  tab.set("sources");
  close();
  tell("已复制到「" + group.title + "」");
  flush();
}
export function removeSource(id: string) {
  if (queuedSource(id)) return tell("待发消息正在引用这份资料，请先取回消息");
  change({ sources: data().sources.filter((s) => s.id !== id), drafts: reviseDrafts(id) });
  close();
  flush();
}
const MiB = 1024 * 1024;
async function fileSource(file: File, group: string): Promise<Source> {
  const title = file.name.trim() || "粘贴的文件";
  if (file.size > MiB) throw Error(title + " 超过单文件 1 MiB 限额");
  const bytes = new Uint8Array(await file.arrayBuffer());
  const base = { id: uid(), project: group, title };
  if (!bytes.length) throw Error(title + " 是空文件");
  if (/^image\//i.test(file.type) || /\.(png|jpe?g|gif|webp)$/i.test(title))
    throw Error(title + " 是图片，当前仅支持 UTF-8 文本");
  let body = "";
  try {
    body = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    throw Error(title + " 无法读取，请使用 UTF-8 文本");
  }
  if (!body || body.includes("\0")) throw Error(title + " 无法读取，请选择非空 UTF-8 文本");
  return { ...base, kind: "file", body, mime: file.type };
}
export async function addFiles(attach: boolean, files?: File[]) {
  const start = epoch(),
    key = draftKey(),
    page = visit();
  const group = sourceGroup();
  // Ask for one beyond the limit so an oversized selection cannot silently lose files.
  const records =
    files ??
    (await Picker.pickFiles({ multiple: true, limit: 9, maxSize: MiB })).map((p) => {
      if (!p.file) throw Error(p.name + " 超过单文件 1 MiB 限额");
      return p.file;
    });
  if (!records.length) return;
  if (records.length > 8 || records.reduce((sum, f) => sum + f.size, 0) > 2 * MiB)
    throw Error("一次最多选择 8 个文件，合计 2 MiB。请分批添加");
  const added = await Promise.all(records.map((file) => fileSource(file, group)));
  if (epoch() !== start || key !== draftKey() || group !== sourceGroup())
    throw Error("项目已切换，请重新添加");
  if (!files && page !== visit()) throw Error("文件面板已关闭，请重新添加");
  const next = [...added, ...data().sources];
  checkSources(next);
  change({ sources: next });
  if (attach) edit({ sources: [...draft().sources, ...added.map((f) => f.id)] });
  if (!files) close();
  tell("已添加 " + added.length + " 个文件" + (attach ? "到消息" : "到资料空间"));
  flush();
}
export function validUrl(url: string) {
  try {
    const u = new URL(url);
    return ["http:", "https:"].includes(u.protocol) && !!u.hostname && !u.password && !u.username;
  } catch {
    return false;
  }
}
export async function browse(url: string) {
  if (!validUrl(url)) return tell("仅允许打开 http 或 https 网页");
  if (!(await openUrl(url)).opened) throw Error("当前系统无法打开该链接");
}
export async function copy(text: string) {
  const state = await Clipboard.writeText(text);
  if (state === "failed") throw Error("请允许访问剪贴板");
  tell(state === "requested" ? "已请求写入剪贴板" : "已复制到剪贴板");
}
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

// Only local ownership and its unsent draft are removed. The Mini session
// belongs to Peri and is not a client deletion target.
export function forgetThread(id: string) {
  const current = thread();
  if (!current || current.id !== id) return;
  if (activeThread() === id || busy()) return tell("请先结束当前操作");
  if (data().queued?.["t:" + id]) return tell("请先取回待发消息");
  const drafts = { ...data().drafts };
  delete drafts["t:" + id];
  unlinkSession(id);
  change({ drafts });
  navigate(current.project);
  void flush().then((saved) => {
    if (saved) tell("已移除本地归属，Peri 会话仍保留");
  });
}
