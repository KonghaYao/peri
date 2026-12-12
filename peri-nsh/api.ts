import { batch, platform, UrlScheme, signal } from "nsh";
import {
  demo,
  draftKey,
  data,
  thread,
  hostOptions,
  plugins,
  switchWorkspace,
  port,
  pairing,
  instance,
  busy,
  activeThread,
  tell,
  fail,
  change,
  openThread,
  show,
  panel,
  epoch,
  visit,
  remember,
} from "./store";
import { uid, type Message, type Options, type Plugin, type Thread } from "./domain";
export const web = platform.os === "web";
export const pending = signal("");
export const remote = signal<{ sessionId: string; title: string; updatedAt?: string }[]>([]);
export const cursor = signal("");
const prepared = new Map<string, string>();
export const session = () => prepared.get(draftKey()) || thread()?.sessionId;
export function usedSession(key: string) {
  prepared.delete(key);
}
type Address = { port: string; pairing: string; instance: string };
type HistoryPage = { sessions: ReturnType<typeof remote>; nextCursor?: string };
const live = (): Address => ({ port: port(), pairing: pairing(), instance: instance() });
export function origin(target = live()) {
  if (web) {
    const u = new URL(UrlScheme.url() || "http://127.0.0.1:49168/");
    if (u.hostname !== "127.0.0.1" || u.protocol !== "http:")
      throw Error("请使用本机 Peri 服务提供的地址打开网页");
    return u.origin;
  }
  if (!/^\d{1,5}$/.test(target.port) || +target.port < 1 || +target.port > 65535)
    throw Error("请填写本地服务端口");
  return "http://127.0.0.1:" + target.port;
}
class ServerError extends Error {
  constructor(
    message: string,
    readonly code?: string,
  ) {
    super(message);
  }
}
export async function post(method: string, body: object, signal?: AbortSignal, target = live()) {
  const r = await fetch(origin(target) + "/api/" + method, {
    method: "POST",
    redirect: "error",
    headers: {
      "Content-Type": "application/json",
      "X-Peri-Client": "nsh-1",
      ...(target.instance ? { "X-Peri-Instance": target.instance } : {}),
      ...(!web ? { Authorization: "Bearer " + target.pairing.trim() } : {}),
    },
    body: JSON.stringify(body),
    signal: signal ?? AbortSignal.timeout(30000),
  });
  if (!r.ok) {
    const text = await r.text();
    let details: { error?: string; code?: string };
    try {
      details = JSON.parse(text);
    } catch {
      details = { error: text.slice(0, 200) };
    }
    throw new ServerError(details.error || "Peri 服务返回 HTTP " + r.status, details.code);
  }
  return r;
}
export async function api<T>(method: string, body: object = {}, target = live()): Promise<T> {
  return (await post(method, body, undefined, target)).json() as Promise<T>;
}
export async function launchDesktop() {
  const target = live();
  if (!target.instance) target.instance = (await api<{ instanceId: string }>("info", {}, target)).instanceId;
  return api("desktop", {}, target);
}
export async function guarded(f: () => Promise<void>) {
  if (activeThread() || busy()) {
    tell("请先等待当前操作完成，或停止生成");
    return;
  }
  busy.set(true);
  pending.set("");
  try {
    await f();
  } catch (e) {
    pending.set(String(e));
    fail(e);
  } finally {
    busy.set(false);
  }
}
export async function connect(sample: boolean, newPort = port(), secret = pairing()) {
  await guarded(async () => {
    const page = visit();
    let path = "",
      history: HistoryPage = { sessions: [] };
    const next = { port: newPort.trim(), pairing: secret.trim(), instance: "" };
    if (!sample) {
      if (!web && !next.pairing) throw Error("请输入终端显示的桌面配对码");
      const info = await api<{ cwd: string; version: string; instanceId: string }>("info", {}, next);
      if (info.version !== "1" || !info.cwd || !info.instanceId) throw Error("当前服务版本不兼容");
      path = info.cwd;
      next.instance = info.instanceId;
      history = await api<HistoryPage>("list", {}, next);
    }
    if (panel() !== "connect" || page !== visit()) return;
    if (!(await switchWorkspace(sample, path, page))) return;
    batch(() => {
      prepared.clear();
      if (!sample) {
        port.set(next.port);
        pairing.set(next.pairing);
        instance.set(next.instance);
      }
      remote.set(history.sessions);
      cursor.set(history.nextCursor || "");
    });
    tell(sample ? "已切换到演示模式" : "已连接 Peri");
    void remember(sample);
  });
}
export async function historyPage(more = false) {
  const res = await api<HistoryPage>("list", more ? { cursor: cursor() } : {});
  const items = more ? remote().slice() : [];
  const seen = new Set(items.map((t) => t.sessionId));
  for (const t of res.sessions)
    if (!seen.has(t.sessionId)) {
      items.push(t);
      seen.add(t.sessionId);
    }
  remote.set(items);
  cursor.set(res.nextCursor || "");
}
export function useOptions(v: Options, key = draftKey()) {
  const { models, efforts, model, effort } = v;
  if (models) hostOptions.update((old) => ({ ...old, [key]: { models, efforts, model, effort } }));
}
export const conflict = signal<{ local: Thread; incoming: Thread } | null>(null);
function acceptImport(t: Thread, copy?: Thread) {
  const threads = data().threads.filter((item) => item.id !== t.id);
  if (copy)
    threads.push({
      ...copy,
      id: uid(),
      title: copy.title + " · 本机副本",
      sessionId: undefined,
      archived: true,
      localSnapshot: true,
      pendingTasks: undefined,
    });
  change({ threads: [t, ...threads] });
  openThread(t.id);
}
export function resolveImport(update: boolean) {
  const result = conflict();
  if (!result) return;
  conflict.set(null);
  if (update) acceptImport(result.incoming, result.local);
  else openThread(result.local.id);
}
function sameHistory(local: Message[], incoming: Message[]) {
  return (
    local.length === incoming.length &&
    local.every((m, i) => {
      const other = incoming[i];
      return (
        !m.failed &&
        !m.retry &&
        m.role === other.role &&
        m.text === other.text &&
        JSON.stringify(m.files ?? []) === JSON.stringify(other.files ?? [])
      );
    })
  );
}
export async function importThread(id: string) {
  await guarded(async () => {
    const page = visit();
    const r = await api<{ messages: Message[] }>("load", { sessionId: id });
    const old = data().threads.find((t) => t.sessionId === id);
    const info = remote().find((t) => t.sessionId === id);
    const t: Thread = {
      archived: old?.archived,
      id: old?.id || uid(),
      project: old?.project || "",
      title: old?.title || info?.title || "Peri 会话",
      messages: r.messages.map((m) => ({ ...m, imported: true })),
      updated: Date.parse(info?.updatedAt || "") || Date.now(),
      sessionId: id,
    };
    if (panel() !== "history" || page !== visit()) return;
    if (old && !sameHistory(old.messages, t.messages)) {
      conflict.set({ local: old, incoming: t });
      show("sync");
      return;
    }
    if (old) openThread(old.id);
    else acceptImport(t);
  });
}
let resume: (() => void) | undefined;
export function authorizeFork() {
  const action = resume;
  resume = undefined;
  action?.();
}
export async function ensureSession(
  allowFork: boolean,
  retry: () => void,
  signal?: AbortSignal,
): Promise<boolean> {
  const key = draftKey(),
    instanceAtStart = epoch();
  const valid = () => key === draftKey() && instanceAtStart === epoch();
  const original = session(),
    page = visit();
  try {
    const res = await post("prepare", { sessionId: original, ...(allowFork ? { allowFork } : {}) }, signal);
    const r = (await res.json()) as Options & { sessionId: string };
    if (!valid() || visit() !== page || signal?.aborted) return false;
    // The host releases its prior empty session on a workspace change. Such
    // sessions have no ACP history and cannot be looked up or forked.
    prepared.clear();
    prepared.set(key, r.sessionId);
    if (original && original !== r.sessionId) {
      const id = thread()?.id;
      change({ threads: data().threads.map((t) => (t.id === id ? { ...t, sessionId: r.sessionId } : t)) });
      tell("已从历史创建续聊分支");
    }
    useOptions(r, key);
    return true;
  } catch (e) {
    if (!valid() || visit() !== page || signal?.aborted) return false;
    if (e instanceof ServerError && e.code === "PERI_SCOPE" && original && !thread()?.sessionId) {
      prepared.delete(key);
      return await ensureSession(false, retry, signal);
    }
    if (e instanceof ServerError && e.code === "PERI_FORK_REQUIRED" && valid() && !allowFork) {
      const before = panel();
      resume = () => {
        batch(() => {
          show(before);
          if (valid()) retry();
        });
      };
      show("fork");
      return false;
    }
    throw e;
  }
}
export async function prepare(withPlugins: boolean, allowFork = false) {
  if (demo() || busy()) return;
  await guarded(async () => {
    const key = draftKey();
    if (!(await ensureSession(allowFork, () => void prepare(withPlugins, true)))) return;
    if (withPlugins) {
      const list = await api<Plugin[]>("plugins", { sessionId: session() });
      if (draftKey() === key) plugins.set(list);
    }
  });
}
