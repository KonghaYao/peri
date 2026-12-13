import { batch, platform, UrlScheme, signal } from "nsh";
import {
  desktopAvailable,
  discover,
  miniMode,
  switchWorkspace,
  port,
  pairing,
  instance,
  busy,
  activeThread,
  ready,
  tell,
  fail,
  visit,
  remember,
  remote,
  cursor,
  dotSession,
} from "./store";
import { type SessionInfo } from "./domain";
export const web = platform.os === "web";
export const pending = signal("");
export const connecting = signal(false);
export const connectError = signal("");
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
    let details: { error?: string };
    try {
      details = JSON.parse(text);
    } catch {
      details = { error: text.slice(0, 200) };
    }
    throw Error(details?.error || "Peri 服务返回 HTTP " + r.status);
  }
  return r;
}
export async function api<T>(method: string, body: object = {}, target = live()): Promise<T> {
  return (await post(method, body, undefined, target)).json() as Promise<T>;
}
export async function launchDesktop() {
  if (!desktopAvailable() || !instance()) throw Error("本机服务未配置桌面应用");
  return api("desktop");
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
  const next = { port: newPort.trim(), pairing: secret.trim(), instance: "" };
  if (!web && !next.pairing) throw Error("请输入终端显示的桌面配对码");
  const info = await api<{
    cwd: string;
    version: string;
    instanceId: string;
    dotSessionId?: string;
    backend: string;
    desktop: boolean;
    miniMode: "managed" | "external";
  }>("info", {}, next);
  if (
    info.version !== "1" || !info.cwd || !info.instanceId ||
    info.backend !== "mini" || !["managed", "external"].includes(info.miniMode)
  ) throw Error("当前服务版本不兼容，请连接 Peri Mini");
  next.instance = info.instanceId;
  const history = await api<HistoryPage>("list", {}, next);
  if (!Array.isArray(history.sessions)) throw Error("会话列表格式无效");
  if (!(await switchWorkspace(info.cwd, page))) return false;
  batch(() => {
    desktopAvailable.set(info.desktop === true);
    miniMode.set(info.miniMode);
    port.set(next.port);
    pairing.set(next.pairing);
    instance.set(next.instance);
    dotSession.set(typeof info.dotSessionId === "string" ? info.dotSessionId : "");
    discover(history.sessions);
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
  if (!web || connecting() || busy()) return;
  connecting.set(true);
  connectError.set("");
  try {
    const page = visit();
    if (!(await attach(port(), "", page))) throw Error("连接已取消，请重试");
  } catch (e) {
    connectError.set(e instanceof Error ? e.message : String(e));
  } finally {
    connecting.set(false);
  }
}
export async function ensureSession(
  body: { sessionId: string } | { title?: string; model?: string },
  signal: AbortSignal,
) {
  const result = (await (await post("prepare", body, signal)).json()) as { sessionId: string; model?: string };
  if (!result.sessionId || typeof result.sessionId !== "string") throw Error("Peri 未返回会话标识");
  if ("sessionId" in body && result.sessionId !== body.sessionId) throw Error("Peri 未保持同一会话标识");
  return result;
}
