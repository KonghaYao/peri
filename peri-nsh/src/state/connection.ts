import { signal, Storage } from "nsh";
import { locationKey } from "../storage/snapshot";
import { tell } from "./shell";

export const miniMode = signal<"managed" | "external" | "">("");
export const desktopAvailable = signal(false);
export const pairing = signal("");
export const port = signal("49168");
export const cwd = signal("");
export const instance = signal("");

export async function restorePort() {
  const lastPort = await Storage.getItem(locationKey);
  if (lastPort && /^\d{1,5}$/.test(lastPort) && +lastPort > 0 && +lastPort <= 65535) port.set(lastPort);
}
export async function rememberPort() {
  // Save only a hint. Opening the app never sends a pairing code or starts Peri.
  try {
    await Storage.setItem(locationKey, port());
  } catch (e) {
    tell("连接偏好未保存 · " + String(e));
  }
}
