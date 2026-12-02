import { describe, expect, test, afterEach } from "bun:test";
import { Database } from "bun:sqlite";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "fs";
import { tmpdir } from "os";
import { join } from "path";
import { createApp } from "./app.js";
import { loadConfig } from "./server.js";
import { scanCwdFiles, ViewerDataAdapter } from "./data_adapter.js";
import type { NormalizedViewerMessage, ViewerDataSource, ViewerThread } from "./routes/api.js";

const thread: ViewerThread = {
  id: "thread-1",
  title: "fixture",
  cwd: "/tmp/project",
  created_at: "2026-01-01T00:00:00.000Z",
  updated_at: "2026-01-01T00:00:01.000Z",
  message_count: 3,
  parent_thread_id: null,
  hidden: 0,
  agent_status: "done",
};

const messages: NormalizedViewerMessage[] = [
  {
    messageId: "m1",
    threadId: thread.id,
    sequence: 1,
    origin: "own",
    role: "assistant",
    text: "",
    calls: [
      { id: "call-1", name: "Read", arguments: { path: "a.rs" }, source: "tool_calls" },
      { id: "call-2", name: "Grep", arguments: { pattern: "needle" }, source: "content" },
    ],
    results: [],
    excludedFromContext: false,
    truncated: false,
    isSummary: false,
    parseIssues: [],
  },
  {
    messageId: "m2",
    threadId: thread.id,
    sequence: 2,
    origin: "own",
    role: "tool",
    text: "",
    calls: [],
    results: [
      { id: "call-1", content: "missing file", isError: true, source: "message" },
    ],
    excludedFromContext: false,
    truncated: false,
    isSummary: false,
    parseIssues: [],
  },
];

const tempDirs: string[] = [];
afterEach(() => { for (const dir of tempDirs.splice(0)) rmSync(dir, { recursive: true, force: true }); });

function fixtureSource(): ViewerDataSource {
  return {
    close() {},
    getStats: () => ({ totalThreads: 1, visibleThreads: 1, totalMessages: 3, roleDistribution: { assistant: 1, tool: 1 }, totalToolErrors: 1 }),
    getAgentStatusDist: () => [{ agent_status: "done", count: 1 }],
    loadAllSubAgents: () => [],
    getTimeline: () => [{ date: "2026-01-01", count: 1 }],
    getDistinctCwds: () => [thread.cwd],
    loadThreadsPaginated: () => [thread],
    getThreadCount: () => 1,
    loadSubAgents: () => [],
    getThreadById: (id) => id === thread.id ? thread : null,
    loadMessages: (id) => id === thread.id ? messages : [],
    loadMessagesPage: (id, offset, limit) => id === thread.id ? messages.slice(offset, offset + limit) : [],
    getMessageCount: (id) => id === thread.id ? messages.length : 0,
    getToolStats: () => [{ name: "Read", count: 1, resultCount: 1, knownResultCount: 1, unknownResultCount: 0, errorCount: 1, errorRate: 100 }],
    getRecentToolErrors: () => [{ msg_rowid: 2, thread_id: thread.id, content: "missing file", role: "tool", thread_title: thread.title }],
    getReadHeatmap: (cwd, days, includeUnread) => ({
      cwd,
      days,
      since: new Date(Date.now() - days * 86_400_000).toISOString(),
      root: {
        name: "project",
        path: cwd,
        kind: "dir",
        total: 1,
        children: [
          { name: "a.rs", path: "a.rs", kind: "file", count: 1 },
          ...(includeUnread ? [{ name: "b.rs", path: "b.rs", kind: "file" as const, count: 0 }] : []),
        ],
      },
      totalReads: 1,
      files: 1,
      unreadFiles: includeUnread ? 1 : 0,
      totalFiles: includeUnread ? 2 : 1,
      dirs: 0,
      externalReads: 0,
      pathlessReads: 0,
      worktreeReads: 0,
      worktrees: 0,
      scanTruncated: false,
      elapsedMs: 1,
      generatedAt: "2026-01-01T00:00:00.000Z",
    }),
    searchMessages: () => ({ rows: [{ thread_id: thread.id, role: "assistant", content: "needle", thread_title: thread.title }], total: 1 }),
  };
}

async function json(response: Response): Promise<any> {
  return response.json();
}

describe("cwd file scan", () => {
  test("skips excluded directories, symlinks and .DS_Store", () => {
    const root = mkdtempSync(join(tmpdir(), "peri-viewer-scan-"));
    tempDirs.push(root);
    const excluded = [".git", ".worktrees", "target", "node_modules", "dist", "build", "coverage", ".next", ".turbo", ".cache", "__pycache__", ".venv", "venv"];
    for (const directory of excluded) {
      mkdirSync(join(root, directory), { recursive: true });
      writeFileSync(join(root, directory, "ignored.txt"), "");
    }
    mkdirSync(join(root, ".claude"), { recursive: true });
    mkdirSync(join(root, "docs"), { recursive: true });
    mkdirSync(join(root, "src"), { recursive: true });
    writeFileSync(join(root, ".claude", "settings.json"), "");
    writeFileSync(join(root, "docs", "readme.md"), "");
    writeFileSync(join(root, "src", "a.ts"), "");
    writeFileSync(join(root, "src", "b.ts"), "");
    writeFileSync(join(root, ".DS_Store"), "");
    symlinkSync(join(root, "src"), join(root, "linkdir"));
    symlinkSync(join(root, "src", "a.ts"), join(root, "linkfile.ts"));

    const scan = scanCwdFiles(root);
    expect(scan.truncated).toBe(false);
    expect(scan.files).toEqual([".claude/settings.json", "docs/readme.md", "src/a.ts", "src/b.ts"]);
    for (const directory of excluded) {
      expect(scan.files.some((file) => file.startsWith(`${directory}/`))).toBe(false);
    }
    expect(scan.files).not.toContain(".DS_Store");
    expect(scan.files).not.toContain("linkfile.ts");
    expect(scan.files.some((file) => file.startsWith("linkdir/"))).toBe(false);
  });

  test("truncates deterministically at maxFiles", () => {
    const root = mkdtempSync(join(tmpdir(), "peri-viewer-scan-limit-"));
    tempDirs.push(root);
    for (const file of ["a.txt", "b.txt", "c.txt"]) writeFileSync(join(root, file), "");

    const scan = scanCwdFiles(root, 2);
    expect(scan.truncated).toBe(true);
    expect(scan.files).toEqual(["a.txt", "b.txt"]);
  });

  test("returns an empty scan for a missing root", () => {
    const root = join(tmpdir(), `peri-viewer-scan-missing-${Date.now()}`);
    expect(scanCwdFiles(root)).toEqual({ files: [], truncated: false });
  });
});

describe("viewer API contract", () => {
  test("reads schema 11 configuration and history without retired cache columns", async () => {
    const dir = mkdtempSync(join(tmpdir(), "peri-viewer-"));
    tempDirs.push(dir);
    const path = join(dir, "schema11.db");
    const db = new Database(path);
    db.exec(`PRAGMA user_version=11;
      CREATE TABLE threads(id TEXT PRIMARY KEY,title TEXT,cwd TEXT,created_at TEXT,updated_at TEXT,message_count INTEGER,parent_thread_id TEXT,snapshot_at_message_id TEXT,hidden INTEGER,cancel_policy TEXT,config TEXT,frozen_context TEXT,inherited_context TEXT,agent_status TEXT);
      CREATE TABLE messages(message_id TEXT PRIMARY KEY,thread_id TEXT,role TEXT,content TEXT,truncated INTEGER,excluded INTEGER,projection TEXT);
      INSERT INTO threads VALUES ('t1','fixture','/tmp','2026-01-01','2026-01-01',1,NULL,NULL,0,'default','{"model":"retained"}',NULL,NULL,'done');
      INSERT INTO messages VALUES ('m1','t1','user','{"role":"user","content":"hello"}',0,0,NULL);`);
    db.close();
    const source = await ViewerDataAdapter.open(path);
    try {
      expect(source.getThreadById("t1")).toMatchObject({ id: "t1", title: "fixture", agent_status: "done" });
      expect(source.getThreadById("t1")).not.toHaveProperty("cached_context");
      expect(source.getThreadById("t1")).not.toHaveProperty("context_cache_epoch");
      expect(source.loadMessages("t1")[0]).toMatchObject({ messageId: "m1", role: "user", text: "hello", sequence: 1 });
      expect(source.getStats().totalMessages).toBe(1);
    } finally {
      source.close();
    }
    const reader = new Database(path, { readonly: true });
    try {
      expect(reader.query("SELECT config FROM threads WHERE id='t1'").get()).toEqual({ config: '{"model":"retained"}' });
      expect(reader.query("PRAGMA user_version").get()).toEqual({ user_version: 11 });
    } finally {
      reader.close();
    }
  });

  test("fails clearly for a missing or incompatible database", async () => {
    await expect(ViewerDataAdapter.open("/tmp/peri-viewer-does-not-exist.db")).rejects.toThrow();
    const dir = mkdtempSync(join(tmpdir(), "peri-viewer-"));
    tempDirs.push(dir);
    const path = join(dir, "bad.db");
    const db = new Database(path);
    db.exec("CREATE TABLE threads(id TEXT); CREATE TABLE messages(message_id TEXT,thread_id TEXT,role TEXT,content TEXT);");
    db.close();
    await expect(ViewerDataAdapter.open(path)).rejects.toThrow(/incompatible session schema/);
  });

  test("uses shared normalization for top-level calls, dual writes and error pairing", async () => {
    const dir = mkdtempSync(join(tmpdir(), "peri-viewer-"));
    tempDirs.push(dir);
    const path = join(dir, "fixture.db");
    const db = new Database(path);
    db.exec(`
      CREATE TABLE threads(id TEXT PRIMARY KEY,title TEXT,cwd TEXT,created_at TEXT,updated_at TEXT,message_count INTEGER,parent_thread_id TEXT,hidden INTEGER,agent_status TEXT);
      CREATE TABLE messages(message_id TEXT PRIMARY KEY,thread_id TEXT,role TEXT,content TEXT,truncated INTEGER,excluded INTEGER,projection TEXT);
      INSERT INTO threads VALUES ('t1','fixture','/tmp','2026-01-01','2026-01-01',2,NULL,0,'done');
      INSERT INTO messages VALUES ('m1','t1','assistant','{"role":"assistant","content":[{"type":"tool_use","id":"c1","name":"Read","input":{"path":"a"}}],"tool_calls":[{"id":"c1","function":{"name":"Read","arguments":"{\\"path\\":\\"a\\"}"}}]}',0,0,NULL);
      INSERT INTO messages VALUES ('m2','t1','tool','{"role":"tool","tool_call_id":"c1","content":"missing","is_error":true}',0,0,NULL);
    `);
    db.close();
    const source = await ViewerDataAdapter.open(path);
    try {
      const normalized = source.loadMessages("t1");
      expect(normalized[0]?.calls).toHaveLength(1);
      expect(normalized[1]?.results[0]).toMatchObject({ id: "c1", isError: true });
      expect(source.getToolStats()).toEqual([{ name: "Read", count: 1, resultCount: 1, knownResultCount: 1, unknownResultCount: 0, errorCount: 1, errorRate: 100 }]);
      expect(source.getRecentToolErrors(1)[0]).toMatchObject({ msg_rowid: 2, thread_id: "t1", content: "missing" });
    } finally {
      source.close();
    }
  });

  test("aggregates recent cwd-aligned Read calls and filters by thread created_at", async () => {
    const dir = mkdtempSync(join(tmpdir(), "peri-viewer-heatmap-"));
    tempDirs.push(dir);
    const path = join(dir, "fixture.db");
    const cwd = join(dir, "project");
    const now = Date.now();
    const recent = new Date(now - 86_400_000).toISOString();
    const older = new Date(now - 20 * 86_400_000).toISOString();
    for (const directory of ["src", "lib", "docs", "target", "node_modules", ".git", ".worktrees/wt-a/src"]) {
      mkdirSync(join(cwd, directory), { recursive: true });
    }
    for (const file of [
      "README.md",
      "src/a.ts",
      "src/b.ts",
      "src/c.ts",
      "lib/b.ts",
      "old.ts",
      "docs/unread.md",
      "target/ignored.ts",
      "node_modules/ignored.js",
      ".git/config",
      ".worktrees/wt-a/src/a.ts",
      ".DS_Store",
    ]) {
      writeFileSync(join(cwd, file), "");
    }
    const inherited = JSON.stringify({
      version: 1,
      payloads: [JSON.stringify({ version: 1, type: "message", message: { id: "inherited-read", role: "assistant", content: [{ type: "tool_use", id: "i1", name: "Read", input: { file_path: "inherited.ts" } }] } })],
      flags: {},
    });
    const db = new Database(path);
    db.exec(`
      CREATE TABLE threads(id TEXT PRIMARY KEY,title TEXT,cwd TEXT,created_at TEXT,updated_at TEXT,message_count INTEGER,parent_thread_id TEXT,hidden INTEGER,agent_status TEXT,inherited_context TEXT);
      CREATE TABLE messages(message_id TEXT PRIMARY KEY,thread_id TEXT,role TEXT,content TEXT,truncated INTEGER,excluded INTEGER,projection TEXT);
    `);
    const addThread = db.query("INSERT INTO threads VALUES (?,?,?,?,?,?,?,?,?,?)");
    addThread.run("root", "root", cwd, recent, recent, 3, null, 0, "done", null);
    addThread.run("child", "child", cwd, recent, recent, 1, "root", 1, "done", inherited);
    addThread.run("other", "other", "/tmp/peri-other-fixture", recent, recent, 1, null, 0, "done", null);
    addThread.run("old", "old", cwd, older, recent, 1, null, 0, "done", null);
    const addMessage = db.query("INSERT INTO messages VALUES (?,?,?,?,?,?,?)");
    addMessage.run("r1", "root", "assistant", JSON.stringify({
      role: "assistant",
      tool_calls: [
        { id: "c1", function: { name: "Read", arguments: JSON.stringify({ file_path: "src/a.ts" }) } },
        { id: "c2", function: { name: "Read", arguments: JSON.stringify({ file_path: "src/a.ts" }) } },
        { id: "c3", function: { name: "Read", arguments: { path: "README.md" } } },
        { id: "c4", function: { name: "Read", arguments: { file_path: "../outside.ts" } } },
        { id: "c5", function: { name: "Read", arguments: {} } },
        { id: "c6", function: { name: "Grep", arguments: { path: "src/a.ts" } } },
        { id: "c11", function: { name: "Read", arguments: JSON.stringify({ file_path: ".worktrees/wt-a/src/a.ts" }) } },
      ],
    }), 0, 0, null);
    addMessage.run("r2", "root", "assistant", JSON.stringify({
      role: "assistant",
      content: [{ type: "tool_use", id: "c7", name: "Read", input: { path: `${cwd}/lib/b.ts` } }],
    }), 0, 0, null);
    addMessage.run("r3", "root", "user", JSON.stringify({
      role: "user",
      content: [{ type: "tool_use", id: "u1", name: "Read", input: { file_path: "ignored-user.ts" } }],
    }), 0, 0, null);
    addMessage.run("c1", "child", "assistant", JSON.stringify({
      role: "assistant",
      tool_calls: [{ id: "c8", function: { name: "Read", arguments: JSON.stringify({ file_path: "src/c.ts" }) } }],
    }), 0, 0, null);
    addMessage.run("o1", "other", "assistant", JSON.stringify({
      role: "assistant",
      tool_calls: [{ id: "c9", function: { name: "Read", arguments: JSON.stringify({ file_path: "x.ts" }) } }],
    }), 0, 0, null);
    addMessage.run("old-row", "old", "assistant", JSON.stringify({
      role: "assistant",
      tool_calls: [{ id: "c10", function: { name: "Read", arguments: JSON.stringify({ file_path: "old.ts" }) } }],
    }), 0, 0, null);
    db.close();

    const source = await ViewerDataAdapter.open(path);
    try {
      const heatmap = source.getReadHeatmap(cwd, 14, true);
      expect(heatmap).toMatchObject({
        cwd,
        days: 14,
        totalReads: 6,
        files: 4,
        unreadFiles: 3,
        totalFiles: 7,
        dirs: 3,
        externalReads: 1,
        pathlessReads: 1,
        worktreeReads: 1,
        worktrees: 1,
        scanTruncated: false,
      });
      expect(heatmap.root).toMatchObject({ kind: "dir", path: cwd, total: 6 });
      expect(heatmap.root.children.map((node) => node.name)).toEqual(["src", "lib", "docs", "README.md", "old.ts"]);
      const allNames: string[] = [];
      const walk = (node: any): void => {
        allNames.push(node.name);
        if (node.kind === "dir") node.children.forEach(walk);
      };
      walk(heatmap.root);
      for (const excluded of ["target", "node_modules", ".git", ".worktrees", ".DS_Store"]) {
        expect(allNames).not.toContain(excluded);
      }
      const src = heatmap.root.children[0];
      expect(src).toMatchObject({ name: "src", kind: "dir", total: 4 });
      expect(src.kind === "dir" ? src.children.map((node) => [node.name, node.kind === "file" ? node.count : node.total]) : [])
        .toEqual([["a.ts", 3], ["c.ts", 1], ["b.ts", 0]]);
      const docs = heatmap.root.children.find((node) => node.name === "docs");
      expect(docs?.kind === "dir" ? docs.total : -1).toBe(0);
      expect(docs?.kind === "dir" ? docs.children.map((node) => [node.name, node.kind === "file" ? node.count : node.total]) : [])
        .toEqual([["unread.md", 0]]);
      const oldFile = heatmap.root.children.find((node) => node.name === "old.ts");
      expect(oldFile?.kind === "file" ? oldFile.count : -1).toBe(0);
      expect(heatmap.elapsedMs).toBeGreaterThanOrEqual(0);
      expect(Number.isNaN(Date.parse(heatmap.generatedAt))).toBe(false);
      expect(Number.isNaN(Date.parse(heatmap.since))).toBe(false);

      const readOnly = source.getReadHeatmap(cwd, 14, false);
      expect(readOnly).toMatchObject({
        totalReads: 6,
        files: 4,
        unreadFiles: 0,
        totalFiles: 4,
        dirs: 2,
        scanTruncated: false,
      });
      expect(readOnly.root.children.map((node) => node.name)).toEqual(["src", "lib", "README.md"]);
      expect(readOnly.root.children.some((node) => node.name === "docs" || node.name === "old.ts")).toBe(false);

      const fullWindow = source.getReadHeatmap(cwd, 3650, true);
      expect(fullWindow).toMatchObject({
        cwd,
        days: 3650,
        totalReads: 7,
        files: 5,
        unreadFiles: 2,
        totalFiles: 7,
        dirs: 3,
        externalReads: 1,
        pathlessReads: 1,
        worktreeReads: 1,
        worktrees: 1,
        scanTruncated: false,
      });
      expect(fullWindow.root.children.map((node) => node.name)).toEqual(["src", "lib", "docs", "README.md", "old.ts"]);

      const trailingSlash = source.getReadHeatmap(`${cwd}/`, 14, true);
      expect(trailingSlash).toMatchObject({ cwd, days: 14, totalReads: 6, files: 4, dirs: 3 });
    } finally {
      source.close();
    }

    const limited = await ViewerDataAdapter.open(path, { maxScanFiles: 3 });
    try {
      const truncated = limited.getReadHeatmap(cwd, 14, true);
      expect(truncated).toMatchObject({ scanTruncated: true, files: 4, unreadFiles: 1, totalFiles: 5 });
    } finally {
      limited.close();
    }
  });

  test("loads a local-only configuration with an explicit database path", () => {
    expect(loadConfig({ PERI_DB_VIEWER_PORT: "9000", PERI_DB_VIEWER_HOST: "0.0.0.0", PERI_DB_PATH: "/tmp/fixture.db" })).toEqual({
      host: "127.0.0.1",
      port: 9000,
      dbPath: "/tmp/fixture.db",
    });
    expect(() => loadConfig({ PERI_DB_VIEWER_PORT: "0" })).toThrow();
  });

  test("serves dashboard, timeline, cwds, threads and tool stats", async () => {
    const app = createApp(fixtureSource());
    const chart = await app.request("/assets/echarts.min.js");
    expect(chart.status).toBe(200);
    expect(chart.headers.get("content-type")).toContain("application/javascript");
    expect((await chart.text()).length).toBeGreaterThan(100_000);
    expect((await json(await app.request("/api/stats"))).totalThreads).toBe(1);
    expect((await json(await app.request("/api/timeline?days=7")))[0].date).toBe("2026-01-01");
    expect((await json(await app.request("/api/cwds")))[0]).toBe(thread.cwd);
    expect((await json(await app.request("/api/threads?perPage=1"))).rows[0].subagent_count).toBe(0);
    expect((await json(await app.request("/api/tools/stats"))).errorRate[0].errorCount).toBe(1);
  });

  test("returns read heatmap data and validates cwd, days and includeUnread", async () => {
    const app = createApp(fixtureSource());
    expect((await app.request("/api/read-heatmap")).status).toBe(400);
    expect((await app.request("/api/read-heatmap?cwd=relative")).status).toBe(400);
    expect((await app.request(`/api/read-heatmap?cwd=${encodeURIComponent("/" + "a".repeat(1024))}`)).status).toBe(400);
    for (const days of ["", "0", "3651", "abc", "1.5"]) {
      expect((await app.request(`/api/read-heatmap?cwd=${encodeURIComponent(thread.cwd)}&days=${days}`)).status).toBe(400);
    }
    for (const includeUnread of ["", "2", "yes", "01", "-1"]) {
      expect((await app.request(`/api/read-heatmap?cwd=${encodeURIComponent(thread.cwd)}&includeUnread=${includeUnread}`)).status).toBe(400);
    }
    const data = await json(await app.request(`/api/read-heatmap?cwd=${encodeURIComponent(thread.cwd)}`));
    expect(data).toMatchObject({
      cwd: thread.cwd,
      days: 14,
      totalReads: 1,
      files: 1,
      unreadFiles: 1,
      totalFiles: 2,
      dirs: 0,
      externalReads: 0,
      pathlessReads: 0,
      worktreeReads: 0,
      worktrees: 0,
      scanTruncated: false,
    });
    expect(data.root).toMatchObject({ kind: "dir", path: thread.cwd, total: 1 });
    expect(data.root.children.map((node: any) => node.name)).toEqual(["a.rs", "b.rs"]);
    expect(Number.isNaN(Date.parse(data.since))).toBe(false);
    expect(Date.parse(data.since)).toBeLessThanOrEqual(Date.now());
    expect(typeof data.elapsedMs).toBe("number");
    expect(typeof data.generatedAt).toBe("string");

    const readOnly = await json(await app.request(`/api/read-heatmap?cwd=${encodeURIComponent(thread.cwd)}&includeUnread=0`));
    expect(readOnly).toMatchObject({ unreadFiles: 0, totalFiles: 1, scanTruncated: false });
    expect(readOnly.root.children.map((node: any) => node.name)).toEqual(["a.rs"]);

    const week = await json(await app.request(`/api/read-heatmap?cwd=${encodeURIComponent(thread.cwd)}&days=7`));
    expect(week.days).toBe(7);
    expect(Date.parse(week.since)).toBeGreaterThan(Date.parse(data.since));
  });

  test("caches read heatmaps per cwd, days and includeUnread", async () => {
    const base = fixtureSource();
    let calls = 0;
    const source: ViewerDataSource = {
      ...base,
      getReadHeatmap: (cwd, days, includeUnread) => {
        calls++;
        return base.getReadHeatmap(cwd, days, includeUnread);
      },
    };
    const app = createApp(source);
    await app.request(`/api/read-heatmap?cwd=${encodeURIComponent(thread.cwd)}&days=14&includeUnread=1`);
    await app.request(`/api/read-heatmap?cwd=${encodeURIComponent(thread.cwd)}&days=14&includeUnread=1`);
    await app.request(`/api/read-heatmap?cwd=${encodeURIComponent(thread.cwd)}&days=14&includeUnread=0`);
    await app.request(`/api/read-heatmap?cwd=${encodeURIComponent(thread.cwd)}&days=7&includeUnread=1`);
    await app.request(`/api/read-heatmap?cwd=${encodeURIComponent("/tmp/other")}&days=14&includeUnread=1`);
    expect(calls).toBe(4);
  });

  test("returns details, normalized messages and search results", async () => {
    const app = createApp(fixtureSource());
    const detail = await json(await app.request(`/api/threads/${thread.id}`));
    expect(detail.thread.id).toBe(thread.id);
    const detailMessages = await json(await app.request(`/api/threads/${thread.id}/messages`));
    expect(detailMessages.messages[0].calls.map((call: any) => call.id)).toEqual(["call-1", "call-2"]);
    expect(detailMessages.messages[1].results[0]).toMatchObject({ id: "call-1", isError: true });
    expect(detailMessages).toMatchObject({ total: 2, offset: 0, perPage: 100, hasMore: false });
    const firstMessagePage = await json(await app.request(`/api/threads/${thread.id}/messages?page=1&perPage=1`));
    const secondMessagePage = await json(await app.request(`/api/threads/${thread.id}/messages?page=2&perPage=1`));
    expect(firstMessagePage).toMatchObject({ total: 2, offset: 0, perPage: 1, hasMore: true });
    expect(secondMessagePage).toMatchObject({ total: 2, offset: 1, perPage: 1, hasMore: false });
    const search = await json(await app.request("/api/search?q=needle&perPage=1"));
    expect(search.total).toBe(1);
  });

  test("rejects missing threads and invalid bounded pagination", async () => {
    const app = createApp(fixtureSource());
    expect((await app.request("/api/threads/missing/messages")).status).toBe(404);
    expect((await app.request("/api/threads?page=0")).status).toBe(400);
    expect((await app.request("/api/threads?perPage=101")).status).toBe(400);
    expect((await app.request("/api/search?q=x&page=nope")).status).toBe(400);
    expect((await app.request("/api/timeline?days=0")).status).toBe(400);
    expect((await app.request("/api/threads/thread-1/messages?perPage=501")).status).toBe(400);
  });

test("rejects missing search query", async () => {
  const app = createApp(fixtureSource());
  expect((await app.request("/api/search")).status).toBe(400);
});

test("does not count inherited parent errors as child errors", async () => {
  const dir = mkdtempSync(join(tmpdir(), "peri-viewer-inherited-"));
  tempDirs.push(dir);
  const path = join(dir, "fixture.db");
  const db = new Database(path);
  const inherited = JSON.stringify({
    version: 1,
    payloads: [JSON.stringify({ version: 1, type: "message", message: { id: "parent-error", role: "tool", tool_call_id: "parent-call", content: "failed", is_error: true } })],
    flags: {},
  });
  db.exec(`
    CREATE TABLE threads(id TEXT PRIMARY KEY,title TEXT,cwd TEXT,created_at TEXT,updated_at TEXT,message_count INTEGER,parent_thread_id TEXT,hidden INTEGER,agent_status TEXT,inherited_context TEXT);
    CREATE TABLE messages(message_id TEXT PRIMARY KEY,thread_id TEXT,role TEXT,content TEXT,truncated INTEGER,excluded INTEGER,projection TEXT);
  `);
  db.query("INSERT INTO threads VALUES (?,?,?,?,?,?,?,?,?,?)").run("parent", "parent", "/tmp", "2026-01-01", "2026-01-01", 1, null, 0, "done", null);
  db.query("INSERT INTO threads VALUES (?,?,?,?,?,?,?,?,?,?)").run("child", "child", "/tmp", "2026-01-02", "2026-01-02", 1, "parent", 0, "done", inherited);
  db.query("INSERT INTO messages VALUES (?,?,?,?,?,?,?)").run("parent-row", "parent", "tool", JSON.stringify({ role: "tool", tool_call_id: "parent-call", content: "failed", is_error: true }), 0, 0, null);
  db.query("INSERT INTO messages VALUES (?,?,?,?,?,?,?)").run("child-row", "child", "assistant", JSON.stringify({ role: "assistant", content: "own" }), 0, 0, null);
  db.close();

  const source = await ViewerDataAdapter.open(path);
  try {
    expect(source.getStats().totalToolErrors).toBe(1);
    const errors = source.getRecentToolErrors(10);
    expect(errors).toHaveLength(1);
    expect(errors[0]).toMatchObject({ thread_id: "parent", msg_rowid: 1 });
    expect(errors[0].msg_rowid).toBeGreaterThan(0);
  } finally { source.close(); }
});

test("keeps unknown and missing result calls out of the known error denominator", async () => {
  const dir = mkdtempSync(join(tmpdir(), "peri-viewer-unknown-"));
  tempDirs.push(dir);
  const path = join(dir, "fixture.db");
  const db = new Database(path);
  db.exec(`
    CREATE TABLE threads(id TEXT PRIMARY KEY,title TEXT,cwd TEXT,created_at TEXT,updated_at TEXT,message_count INTEGER);
    CREATE TABLE messages(message_id TEXT PRIMARY KEY,thread_id TEXT,role TEXT,content TEXT);
    INSERT INTO threads VALUES ('t1','fixture','/tmp','2026-01-01','2026-01-01',3);
  `);
  const add = db.query("INSERT INTO messages VALUES (?,?,?,?)");
  add.run("call-row", "t1", "assistant", JSON.stringify({ role: "assistant", content: [{ type: "tool_use", id: "unknown-call", name: "UnknownTool", input: {} }, { type: "tool_use", id: "missing-call", name: "MissingTool", input: {} }] }));
  add.run("unknown-result", "t1", "tool", JSON.stringify({ role: "tool", tool_call_id: "unknown-call", content: "undetermined" }));
  db.close();

  const source = await ViewerDataAdapter.open(path);
  try {
    const stats = Object.fromEntries(source.getToolStats().map((row) => [row.name, row]));
    expect(stats.UnknownTool).toMatchObject({ count: 1, resultCount: 1, knownResultCount: 0, unknownResultCount: 1, errorRate: null });
    expect(stats.MissingTool).toMatchObject({ count: 1, resultCount: 0, knownResultCount: 0, unknownResultCount: 0, errorRate: null });
  } finally { source.close(); }
});
});
