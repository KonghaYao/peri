import process from "process";
import { platform } from "nsh";
import { writeFile, mkdir } from "fs/promises";

type DownloadHost = {
  document?: { createElement: (s: string) => { href: string; download: string; click: () => void } };
};

export async function exportText(text: string, format: "md" | "json") {
  const dom = (globalThis as unknown as DownloadHost).document;
  const file = "Peri-" + Date.now() + "." + format;
  if (platform.os === "web" && dom) {
    const link = dom.createElement("a");
    const type = format === "json" ? "application/json" : "text/markdown";
    const u = URL.createObjectURL(new Blob([text], { type: type + ";charset=utf-8" }));
    link.href = u;
    link.download = file;
    link.click();
    setTimeout(() => URL.revokeObjectURL(u), 2000);
    return "已请求下载 " + file;
  }
  // On desktops NSH gives the app its own data directory. Never choose the Peri workspace
  // as an export destination, where a future task could inadvertently include the export.
  if (!process.dataDir) throw Error("当前平台没有应用数据目录，可复制文字保存");
  const folder = process.dataDir + "/exports";
  await mkdir(folder, { recursive: true, mode: 0o700 });
  const loc = folder + "/" + file;
  await writeFile(loc, text);
  return "已保存到 " + loc;
}
