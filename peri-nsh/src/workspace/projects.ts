import { type Thread, uid } from "../domain";
import { busy, activeThread, change, data, navigate, flush } from "../state/workspace";
import { close, tell } from "../state/shell";
import { thread, archiveSession, linkSession, unlinkSession } from "../state/sessions";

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
