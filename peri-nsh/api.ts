import { batch, platform, UrlScheme, signal } from "nsh";
import {
  draftKey,
  thread,
  hostOptions,
  switchWorkspace,
  port,
  pairing,
  instance,
  busy,
  activeThread,
  ready,
  tell,
  fail,
  epoch,
  visit,
  remember,
  remote,
  cursor,
  dotSession,
} from "./store";
import { type McpServer, type Options, type SessionInfo } from "./domain";
export const web = platform.os === "web";
export const pending = signal("");
export const connecting = signal(false);
export const connectError = signal("");
const prepared = new Map<string, string>();
const unconfirmed = new Set<string>();
export const session = () => {
  const key = draftKey();
  const preparedId = prepared.get(key);
  if (preparedId) return preparedId;
  const id = thread()?.sessionId;
  return id && !unconfirmed.has(id) ? id : undefined;
};
export function usedSession(key: string) {
  prepared.delete(key);
}
export function confirmSession(id: string) {
  unconfirmed.delete(id);
}
export function unconfirmedSession(id: string) {
  unconfirmed.add(id);
}
type Address = { port: string; pairing: string; instance: string };
type HistoryPage = { sessions: SessionInfo[]; nextCursor?: string };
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
export class ServerError extends Error {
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
async function attach(newPort: string, secret: string, page: number) {
  let path = "",
    history: HistoryPage = {
      sessions: [],
    };
  const next = { port: newPort.trim(), pairing: secret.trim(), instance: "" };
  if (!web && !next.pairing) throw Error("请输入终端显示的桌面配对码");
  const info = await api<{ cwd: string; version: string; instanceId: string; dotSessionId?: string }>(
    "info",
    {},
    next,
  );
  if (info.version !== "1" || !info.cwd || !info.instanceId) throw Error("当前服务版本不兼容");
  path = info.cwd;
  next.instance = info.instanceId;
  history = await api<HistoryPage>("list", {}, next);
  if (!(await switchWorkspace(path, page))) return false;
  batch(() => {
    prepared.clear();
    unconfirmed.clear();
    port.set(next.port);
    pairing.set(next.pairing);
    instance.set(next.instance);
    dotSession.set(typeof info.dotSessionId === "string" ? info.dotSessionId : "");
    remote.set(history.sessions);
    cursor.set(history.nextCursor || "");
  });
  return true;
}
export async function connect(newPort = port(), secret = pairing()) {
  connectError.set("");
  await guarded(async () => {
    const page = visit();
    if (await attach(newPort, secret, page)) {
      tell("已连接 Peri");
      void remember();
    } else throw Error("连接已取消，请重试");
  });
  if (!busy() && !ready() && pending()) connectError.set(pending());
}
// The bridge-served page is same-origin with its API; no manual pairing step is needed there.
export async function autoConnect() {
  if (!web) return;
  connecting.set(true);
  connectError.set("");
  try {
    const page = visit();
    if (await attach(port(), "", page)) tell("已连接 Peri");
    else throw Error("连接已取消，请重试");
  } catch (e) {
    connectError.set(e instanceof Error ? e.message : String(e));
  } finally {
    connecting.set(false);
  }
}
export function useOptions(v: Options, key = draftKey()) {
  const { models, efforts, model, effort } = v;
  if (models) hostOptions.update((old) => ({ ...old, [key]: { models, efforts, model, effort } }));
}
export async function ensureSession(retry: () => void, signal?: AbortSignal): Promise<boolean> {
  const key = draftKey(),
    instanceAtStart = epoch();
  const valid = () => key === draftKey() && instanceAtStart === epoch();
  const original = session(),
    page = visit();
  try {
    const res = await post("prepare", { sessionId: original }, signal);
    const r = (await res.json()) as Options & { sessionId: string };
    if (!valid() || visit() !== page || signal?.aborted) return false;
    if (original && original !== r.sessionId) throw Error("Peri 未保持同一会话标识");
    // The host releases its prior empty session on a workspace change. Such
    // sessions have no ACP history and cannot be looked up.
    prepared.clear();
    prepared.set(key, r.sessionId);
    confirmSession(r.sessionId);
    useOptions(r, key);
    return true;
  } catch (e) {
    if (!valid() || visit() !== page || signal?.aborted) return false;
    if (e instanceof ServerError && e.code === "PERI_SCOPE" && original && !thread()?.sessionId) {
      prepared.delete(key);
      return await ensureSession(retry, signal);
    }
    throw e;
  }
}
export async function prepare() {
  if (busy()) return;
  await guarded(async () => {
    if (!(await ensureSession(() => void prepare()))) return;
  });
}
export async function mcpServers(sessionId?: string) {
  return api<{ servers: McpServer[] }>("mcp", sessionId ? { sessionId } : {});
}
