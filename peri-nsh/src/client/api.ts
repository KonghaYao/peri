import { batch, platform, UrlScheme, signal } from "nsh";
import { desktopAvailable, miniMode, port, pairing, instance, rememberPort } from "../state/connection";
import {
  switchWorkspace,
  busy,
  activeThread,
  ready,
  remote,
  cursor,
  dotUnavailable,
  type DotMapping,
} from "../state/workspace";
import { tell, fail, visit } from "../state/shell";
import { discover } from "../state/sessions";
import type { SessionInfo } from "../domain";

export const web = platform.os === "web";
export const pending = signal("");
export const connecting = signal(false);
export const connectError = signal("");
type Address = { port: string; pairing: string; instance: string };
export type HistoryPage = DotMapping & { sessions: SessionInfo[]; nextCursor?: string };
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
export async function post(method: string, body: object, signal?: AbortSignal, target = live(), creationId?: string) {
  const r = await fetch(origin(target) + "/api/" + method, {
    method: "POST",
    redirect: "error",
    headers: {
      "Content-Type": "application/json",
      "X-Peri-Client": "nsh-1",
      ...(creationId ? { "Idempotency-Key": creationId } : {}),
      ...(target.instance ? { "X-Peri-Instance": target.instance } : {}),
      Authorization: "Bearer " + target.pairing.trim(),
    },
    body: JSON.stringify(body),
    signal: signal ?? AbortSignal.timeout(30000),
  });
  if (!r.ok) {
    if (web && r.status === 401 && target.pairing === webSession()) webSession("");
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
// Session storage is scoped to this tab and origin. Disabled storage only
// means the user will be asked to pair again after reloading.
function webSession(token?: string) {
  const key = "peri.nsh.web-session";
  try {
    const tab = (globalThis as { sessionStorage?: {
      getItem(key: string): string | null;
      setItem(key: string, token: string): void;
      removeItem(key: string): void;
    } }).sessionStorage;
    if (token === undefined) return tab?.getItem(key) || "";
    if (token) tab?.setItem(key, token);
    else tab?.removeItem(key);
  } catch {
    if (token) tell("浏览器限制了临时存储，刷新时需要重新配对");
  }
  return "";
}
async function attach(newPort: string, secret: string, page: number) {
  const next = { port: newPort.trim(), pairing: secret.trim(), instance: "" };
  if (!/^[A-Za-z0-9_-]{1,64}$/.test(next.pairing)) throw Error("请输入终端显示的配对码");
  const response = await post("info", {}, undefined, next);
  const info = (await response.json()) as DotMapping & {
    cwd: string;
    version: string;
    instanceId: string;
    backend: string;
    desktop: boolean;
    miniMode: "managed" | "external";
  };
  if (
    info.version !== "1" || !info.cwd || !info.instanceId ||
    info.backend !== "mini" || !["managed", "external"].includes(info.miniMode)
  ) throw Error("当前服务版本不兼容，请连接 Peri Mini");
  next.instance = info.instanceId;
  if (web) {
    const token = response.headers.get("X-Peri-Web-Session");
    if (!token || !/^[A-Za-z0-9_-]{43}$/.test(token)) throw Error("未收到有效的网页凭据，请检查本机服务版本");
    next.pairing = token;
    webSession(token);
  }
  const history = await api<HistoryPage>("list", {}, next);
  if (!Array.isArray(history.sessions)) throw Error("会话列表格式无效");
  if (!(await switchWorkspace(info.cwd, page))) return false;
  batch(() => {
    desktopAvailable.set(info.desktop === true);
    miniMode.set(info.miniMode);
    port.set(next.port);
    pairing.set(next.pairing);
    instance.set(next.instance);
    discover(history.sessions, history.dotSessionId !== undefined || history.dotUnavailable ? history : info);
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
      if (!dotUnavailable()) tell("已连接 Peri");
      void rememberPort();
    } else throw Error("连接已取消，请重试");
  });
  if (!busy() && !ready() && pending()) connectError.set(pending());
}
export async function autoConnect(code = "") {
  if (!web || connecting() || busy()) return;
  const secret = code.trim() || webSession();
  if (!secret) return;
  connecting.set(true);
  connectError.set("");
  try {
    const page = visit();
    if (!(await attach(port(), secret, page))) throw Error("连接已取消，请重试");
  } catch (e) {
    connectError.set(e instanceof Error ? e.message : String(e));
  } finally {
    connecting.set(false);
  }
}
export async function ensureSession(
  body: { sessionId: string } | { title?: string; model?: string },
  signal: AbortSignal,
  creationId?: string,
) {
  const result = (await (await post("prepare", body, signal, live(), creationId)).json()) as { sessionId: string; model?: string };
  if (!result.sessionId || typeof result.sessionId !== "string") throw Error("Peri 未返回会话标识");
  if ("sessionId" in body && result.sessionId !== body.sessionId) throw Error("Peri 未保持同一会话标识");
  return result;
}
