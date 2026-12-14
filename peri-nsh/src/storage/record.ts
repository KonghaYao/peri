import { createHash, randomUUID } from "crypto";
import { mkdir, readFile, readdir, rename, rmdir, unlink, writeFile } from "fs/promises";

type Storage = {
  getItem(key: string): Promise<string | null>;
  setItem(key: string, value: string): Promise<void>;
};
type Browser = {
  document?: unknown;
  navigator?: { locks?: { request(name: string, action: () => Promise<boolean>): Promise<boolean> } };
  localStorage: { getItem(key: string): string | null };
};
export type WorkspaceRecord = { raw: string | null; save(body: string): Promise<boolean> };

export async function openRecord(
  key: string, storage: Storage, dataDir: string | null, browser = globalThis as unknown as Browser,
): Promise<WorkspaceRecord> {
  if (browser.document) {
    // NSH 0.9 caches values until the storage event. Read its backing entry
    // directly inside the origin-wide lock, including when the event is late.
    const slot = "nsh:dev.peri-code.workspace:" + key;
    const read = () => browser.localStorage.getItem(slot);
    let previous = read();
    return {
      get raw() { return previous; },
      async save(body) {
        const locks = browser.navigator?.locks;
        if (!locks) throw Error("当前浏览器不支持跨窗口保存，请使用支持 Web Locks 的浏览器");
        return locks.request(slot, async () => {
          if (read() !== previous) return false;
          await storage.setItem(key, body);
          if (read() !== body) throw Error("工作区写入未生效，请重新打开");
          previous = body;
          return true;
        });
      },
    };
  }
  if (dataDir) return desktopRecord(dataDir, key, storage);
  // An isolated engine with neither a document nor an app directory has
  // in-memory storage only (e.g. nsh test).
  let previous = await storage.getItem(key);
  return {
    get raw() { return previous; },
    async save(body) {
      if (await storage.getItem(key) !== previous) return false;
      await storage.setItem(key, body);
      previous = body;
      return true;
    },
  };
}

async function revision(current: string) {
  let names: string[];
  try {
    names = await readdir(current);
  } catch (e) {
    if ((e as { code?: string }).code === "ENOENT") return null;
    throw e;
  }
  if (names.length !== 1 || !/^[a-f0-9-]{36}$/.test(names[0])) throw Error("工作区版本无法识别，已保留原数据");
  return names[0];
}

function cleanupError(e: unknown) {
  if ((e as { code?: string }).code !== "ENOENT") console.warn("工作区旧版本清理失败", e);
}

// Desktop NSH rewrites its entire cached Storage map asynchronously. Keep
// independent immutable snapshots and publish only if our marker still exists.
async function desktopRecord(root: string, key: string, storage: Storage): Promise<WorkspaceRecord> {
  const dir = root + "/workspaces/" + createHash("sha256").update(key).digest("hex");
  await mkdir(dir, { recursive: true, mode: 0o700 });
  const current = dir + "/current";
  const file = (id: string) => dir + "/" + id + ".json";
  let previous = await revision(current);
  let raw: string | null;
  if (previous) {
    try {
      raw = await readFile(file(previous), "utf8");
    } catch (e) {
      // A concurrent commit may have retired the file between listing and
      // opening it. Retry once against the new marker, never a stale backup.
      if ((e as { code?: string }).code !== "ENOENT") throw e;
      const next = await revision(current);
      if (!next || next === previous) throw e;
      previous = next;
      raw = await readFile(file(next), "utf8");
    }
  } else raw = await storage.getItem(key);
  return {
    get raw() { return raw; },
    async save(body) {
      const next = randomUUID();
      const stage = dir + "/" + next;
      try {
        await writeFile(file(next), body);
        if (previous) {
          await rename(current + "/" + previous, current + "/" + next);
        } else {
          // Publishing the initial nonempty directory also admits one writer.
          await mkdir(stage, { mode: 0o700 });
          await writeFile(stage + "/" + next, "");
          await rename(stage, current);
        }
      } catch (error) {
        await unlink(file(next)).catch(cleanupError);
        if (!previous) {
          await unlink(stage + "/" + next).catch(cleanupError);
          await rmdir(stage).catch(cleanupError);
        }
        if (await revision(current) !== previous) return false;
        throw error;
      }
      if (previous) await unlink(file(previous)).catch(cleanupError);
      previous = next;
      raw = body;
      return true;
    },
  };
}
