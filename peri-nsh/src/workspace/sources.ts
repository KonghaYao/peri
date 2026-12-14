import { checkSources } from "../storage/snapshot";
import { Picker } from "nsh";
import { uid, type Source } from "../domain";
import { draftKey, draft, edit, sourceGroup, toggleDraftSource } from "../state/drafts";
import { epoch, change, data, project, sources, flush } from "../state/workspace";
import { visit, close, tell, fail, sourceId, tab } from "../state/shell";
import { validUrl } from "../client/system";

export const selected = () => data().sources.find((s) => s.id === sourceId());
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
