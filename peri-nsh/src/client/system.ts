import { Clipboard, openUrl } from "nsh";
import { tell } from "../state/shell";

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
