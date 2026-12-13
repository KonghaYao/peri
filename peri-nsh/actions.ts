import { checkSources } from "./saved";
import { Clipboard, Picker, openUrl } from "nsh";
import { Buffer } from "buffer";
import { type Thread, markdown, uid, type Source } from "./domain";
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
  project,
  chats,
  sources,
  sourceId,
  flush,
  attached,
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
const imageLimit = "每条消息最多附带 8 张图片，请先移除部分图片";
const countImages = (files: Source[]) => files.filter((s) => s.kind === "image").length;
export function toggleSource(s: Source) {
  if (s.kind === "image" && !draft().sources.includes(s.id) && countImages(attached()) >= 8) {
    tell(imageLimit);
    return false;
  }
  toggleDraftSource(s.id);
  return true;
}
export function saveSource(s: Source, attach: boolean) {
  if (!s.title.trim() || !s.body.trim()) return tell("请填写名称和内容");
  if (s.kind === "link" && !validUrl(s.body)) return tell("请填写完整的 http 或 https 地址");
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
  change({ sources: data().sources.filter((s) => s.id !== id), drafts: reviseDrafts(id) });
  close();
  flush();
}
// Clipboard providers may return a missing or generic MIME, or label a converted PNG as JPEG.
function imageType(bytes: Uint8Array) {
  const header = String.fromCharCode(...bytes.subarray(0, 16));
  if (bytes.length >= 33 && header.startsWith("\x89PNG\r\n\x1a\n") && header.slice(12) === "IHDR")
    return "image/png";
  if (bytes.length >= 12 && header.startsWith("\xff\xd8\xff")) return "image/jpeg";
  if (bytes.length >= 14 && /^GIF8[79]a/.test(header)) return "image/gif";
  if (bytes.length >= 20 && header.startsWith("RIFF") && /^WEBPVP8[ LX]/.test(header.slice(8)))
    return "image/webp";
  return "";
}
const MiB = 1024 * 1024;
async function fileSource(file: File, group: string): Promise<Source> {
  const title = file.name.trim() || "粘贴的文件";
  if (file.size > MiB) throw Error(title + " 超过单文件 1 MiB 限额");
  const bytes = new Uint8Array(await file.arrayBuffer());
  const mime = imageType(bytes);
  const base = { id: uid(), project: group, title };
  if (mime) return { ...base, kind: "image", body: Buffer.from(bytes).toString("base64"), mime };
  if (!bytes.length) throw Error(title + " 是空文件");
  if (/^image\/(png|jpe?g|gif|webp)$/i.test(file.type) || /\.(png|jpe?g|gif|webp)$/i.test(title))
    throw Error(title + " 的图片格式无法识别，请重新导出 PNG、JPEG、GIF 或 WebP");
  let body = "";
  try {
    body = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    throw Error(title + " 无法读取，请使用 UTF-8 文本或 PNG、JPEG、GIF、WebP 图片");
  }
  if (!body || body.includes("\0")) throw Error(title + " 无法读取，请选择非空 UTF-8 文本或支持的图片");
  return { ...base, kind: "file", body, mime: file.type };
}
export async function addFiles(attach: boolean, files?: File[]) {
  const start = epoch(),
    key = draftKey(),
    page = visit();
  const group = data().project;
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
  if (epoch() !== start || key !== draftKey() || group !== data().project)
    throw Error("项目已切换，请重新添加");
  if (!files && page !== visit()) throw Error("文件面板已关闭，请重新添加");
  if (attach && countImages(attached()) + countImages(added) > 8) throw Error(imageLimit);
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
export function shared() {
  const t = thread();
  if (t) return markdown(t);
  return [
    "# " + (project()?.title || "Peri"),
    ...chats().map((t) => "• " + t.title),
    ...sources().map((s) => (s.kind === "link" ? "• " + s.title + " " + s.body : "• " + s.title)),
  ].join("\n\n");
}

// Only local ownership and its unsent draft are removed. The ACP session
// belongs to Peri and is not a client deletion target.
export function forgetThread(id: string) {
  const current = thread();
  if (!current || current.id !== id) return;
  if (activeThread() === id || busy()) return tell("请先结束当前操作");
  const drafts = { ...data().drafts };
  delete drafts["t:" + id];
  unlinkSession(id);
  change({ drafts });
  navigate(current.project);
  void flush().then((saved) => {
    if (saved) tell("已移除本地归属，Peri 会话仍保留");
  });
}
