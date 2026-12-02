import { describe, expect, test } from "bun:test";
import { buildReadHeatmap } from "./read-heatmap.js";
import type { NormalizedMessage } from "./types.js";

function message(calls: Array<{ name: string; arguments: unknown }>): NormalizedMessage {
  return {
    messageId: "message-1",
    threadId: "thread-1",
    sequence: 1,
    origin: "own",
    role: "assistant",
    text: "",
    calls: calls.map((call, index) => ({
      id: `call-${index}`,
      name: call.name,
      arguments: call.arguments,
      source: "tool_calls",
      sources: ["tool_calls"],
    })),
    results: [],
    excludedFromContext: false,
    truncated: false,
    isSummary: false,
    parseIssues: [],
  };
}

function readCall(path: unknown, key = "file_path"): NormalizedMessage {
  return message([{ name: "Read", arguments: { [key]: path } }]);
}

describe("buildReadHeatmap", () => {
  test("aligns absolute and relative Read paths to cwd", () => {
    const cwd = "/work/proj";
    const summary = buildReadHeatmap([
      readCall("/work/proj/src/a.ts"),
      readCall("src/b.ts", "path"),
      readCall("./src/c.ts", "filePath"),
      readCall("src//d.ts"),
    ], { cwd, homeDir: "/home/tester" });

    expect(summary).toMatchObject({ cwd, totalReads: 4, files: 4, dirs: 1, externalReads: 0, pathlessReads: 0 });
    const src = summary.root.children[0];
    expect(src).toMatchObject({ name: "src", path: "src", kind: "dir", total: 4 });
    expect(src.kind === "dir" ? src.children.map((node) => node.name) : []).toEqual(["a.ts", "b.ts", "c.ts", "d.ts"]);
    expect(src.kind === "dir" ? src.children.map((node) => node.path) : []).toEqual(["src/a.ts", "src/b.ts", "src/c.ts", "src/d.ts"]);
  });

  test("expands home and normalizes dot segments", () => {
    const summary = buildReadHeatmap([
      readCall("~/proj/src/a.ts"),
      readCall("src/./nested/../b.ts"),
      readCall("~"),
      readCall("/home/tester/other/x.ts"),
    ], { cwd: "/home/tester/proj", homeDir: "/home/tester" });

    expect(summary).toMatchObject({ totalReads: 2, files: 2, dirs: 1, externalReads: 2, pathlessReads: 0 });
    const src = summary.root.children[0];
    expect(src).toMatchObject({ name: "src", kind: "dir", total: 2 });
    expect(src.kind === "dir" ? src.children.map((node) => node.path) : []).toEqual(["src/a.ts", "src/b.ts"]);
  });

  test("separates external and pathless reads", () => {
    const summary = buildReadHeatmap([
      readCall(undefined),
      readCall(null),
      readCall(42),
      message([{ name: "Read", arguments: "not-an-object" }]),
      readCall(""),
      readCall("/work/proj"),
      readCall("../escape.ts"),
      readCall("/elsewhere/x.ts"),
      readCall("src/../../escape2.ts"),
      readCall("src/a.ts"),
    ], { cwd: "/work/proj", homeDir: "/home/tester" });

    expect(summary).toMatchObject({ totalReads: 1, files: 1, dirs: 1, externalReads: 3, pathlessReads: 6 });
  });

  test("aggregates repeated reads and directory totals", () => {
    const summary = buildReadHeatmap([
      readCall("src/a.ts"),
      readCall("src/a.ts"),
      readCall("src/b.ts"),
      readCall("README.md"),
    ], { cwd: "/work/proj", homeDir: "/home/tester" });

    expect(summary).toMatchObject({ totalReads: 4, files: 3, unreadFiles: 0, totalFiles: 3, dirs: 1, externalReads: 0, pathlessReads: 0 });
    expect(summary.root).toMatchObject({ path: "/work/proj", kind: "dir", total: 4 });
    expect(summary.root.children.map((node) => [node.name, node.kind])).toEqual([["src", "dir"], ["README.md", "file"]]);
    const src = summary.root.children[0];
    expect(src.kind === "dir" ? src.total : 0).toBe(3);
    expect(src.kind === "dir" ? src.children.map((node) => [node.name, node.kind === "file" ? node.count : node.total]) : [])
      .toEqual([["a.ts", 2], ["b.ts", 1]]);
  });

  test("merges the same file across worktrees", () => {
    const summary = buildReadHeatmap([
      readCall(".worktrees/a/src/x.rs"),
      readCall("/work/proj/.worktrees/b/src/x.rs"),
    ], { cwd: "/work/proj", homeDir: "/home/tester" });

    expect(summary).toMatchObject({
      totalReads: 2,
      files: 1,
      dirs: 1,
      externalReads: 0,
      pathlessReads: 0,
      worktreeReads: 2,
      worktrees: 2,
    });
    expect(summary.root.children.map((node) => node.name)).toEqual(["src"]);
    const src = summary.root.children[0];
    expect(src.kind === "dir" ? src.children.map((node) => [node.name, node.kind === "file" ? node.count : node.total]) : [])
      .toEqual([["x.rs", 2]]);
  });

  test("collapses consecutive nested worktree prefixes", () => {
    const summary = buildReadHeatmap([
      readCall(".worktrees/a/.worktrees/b/src/x.rs"),
    ], { cwd: "/work/proj", homeDir: "/home/tester" });

    expect(summary).toMatchObject({ totalReads: 1, files: 1, dirs: 1, worktreeReads: 1, worktrees: 2 });
    expect(summary.root.children.map((node) => node.name)).toEqual(["src"]);
    const src = summary.root.children[0];
    expect(src.kind === "dir" ? src.children.map((node) => node.path) : []).toEqual(["src/x.rs"]);
  });

  test("does not collapse worktree lookalikes or non-prefix segments", () => {
    const summary = buildReadHeatmap([
      readCall(".worktrees-other/a/src/x.rs"),
      readCall("src/.worktrees/a/x.rs"),
      readCall("docs/worktrees.md"),
    ], { cwd: "/work/proj", homeDir: "/home/tester" });

    expect(summary).toMatchObject({ totalReads: 3, files: 3, worktreeReads: 0, worktrees: 0 });
    expect(summary.root.children.map((node) => node.name)).toEqual([".worktrees-other", "docs", "src"]);
    expect(summary.root.children.some((node) => node.name === ".worktrees")).toBe(false);
  });

  test("counts worktree roots as pathless and records their names", () => {
    const summary = buildReadHeatmap([
      readCall(".worktrees/a"),
      readCall(".worktrees/b/"),
      readCall(".worktrees/c/.worktrees/d"),
    ], { cwd: "/work/proj", homeDir: "/home/tester" });

    expect(summary).toMatchObject({
      totalReads: 0,
      files: 0,
      dirs: 0,
      pathlessReads: 3,
      worktreeReads: 0,
      worktrees: 4,
    });
    expect(summary.root.children).toEqual([]);
  });

  test("includes filesystem files with zero reads without increasing totals", () => {
    const summary = buildReadHeatmap([
      readCall("src/a.ts"),
    ], { cwd: "/work/proj", homeDir: "/home/tester", files: ["src/a.ts", "src/b.ts", "docs/unread.md"] });

    expect(summary).toMatchObject({
      totalReads: 1,
      files: 1,
      unreadFiles: 2,
      totalFiles: 3,
      dirs: 2,
      externalReads: 0,
      pathlessReads: 0,
    });
    expect(summary.root.total).toBe(1);
    const src = summary.root.children.find((node) => node.name === "src");
    expect(src?.kind === "dir" ? src.total : -1).toBe(1);
    expect(src?.kind === "dir" ? src.children.map((node) => [node.name, node.kind === "file" ? node.count : node.total]) : [])
      .toEqual([["a.ts", 1], ["b.ts", 0]]);
    const docs = summary.root.children.find((node) => node.name === "docs");
    expect(docs?.kind === "dir" ? docs.total : -1).toBe(0);
    expect(docs?.kind === "dir" ? docs.children.map((node) => [node.name, node.kind === "file" ? node.count : node.total]) : [])
      .toEqual([["unread.md", 0]]);
  });

  test("deduplicates listed files and keeps read counts", () => {
    const summary = buildReadHeatmap([
      readCall("src/a.ts"),
    ], { cwd: "/work/proj", homeDir: "/home/tester", files: ["src/a.ts", "src/a.ts", "./src/a.ts", "src/b.ts"] });

    expect(summary).toMatchObject({ totalReads: 1, files: 1, unreadFiles: 1, totalFiles: 2, dirs: 1 });
    const src = summary.root.children[0];
    expect(src.kind === "dir" ? src.children.map((node) => [node.name, node.kind === "file" ? node.count : node.total]) : [])
      .toEqual([["a.ts", 1], ["b.ts", 0]]);
  });

  test("filters invalid filesystem paths", () => {
    const summary = buildReadHeatmap([], {
      cwd: "/work/proj",
      homeDir: "/home/tester",
      files: ["/abs.ts", "../escape.ts", "src/../../escape2.ts", "", ".", "src/ok.ts"],
    });

    expect(summary).toMatchObject({ totalReads: 0, files: 0, unreadFiles: 1, totalFiles: 1, dirs: 1 });
    expect(summary.root.children.map((node) => node.name)).toEqual(["src"]);
    const src = summary.root.children[0];
    expect(src.kind === "dir" ? src.children.map((node) => node.path) : []).toEqual(["src/ok.ts"]);
  });

  test("merges worktree reads with normal filesystem files", () => {
    const summary = buildReadHeatmap([
      readCall(".worktrees/a/src/x.rs"),
      readCall(".worktrees/b/src/x.rs"),
    ], { cwd: "/work/proj", homeDir: "/home/tester", files: ["src/x.rs", "src/other.rs"] });

    expect(summary).toMatchObject({
      totalReads: 2,
      files: 1,
      unreadFiles: 1,
      totalFiles: 2,
      dirs: 1,
      worktreeReads: 2,
      worktrees: 2,
    });
    const src = summary.root.children[0];
    expect(src.kind === "dir" ? src.total : -1).toBe(2);
    expect(src.kind === "dir" ? src.children.map((node) => [node.name, node.kind === "file" ? node.count : node.total]) : [])
      .toEqual([["x.rs", 2], ["other.rs", 0]]);
  });

  test("sorts directories before files by descending totals then name", () => {
    const summary = buildReadHeatmap([
      readCall("docs/guide.md"),
      readCall("docs/guide.md"),
      readCall("docs/guide.md"),
      readCall("src/a.ts"),
      readCall("src/b.ts"),
      readCall("README.md"),
      readCall("README.md"),
      readCall("z.txt"),
      readCall("alpha/x.ts"),
      readCall("alpha/x.ts"),
      readCall("beta/y.ts"),
      readCall("beta/y.ts"),
    ], { cwd: "/work/proj", homeDir: "/home/tester" });

    expect(summary.root.children.map((node) => node.name)).toEqual(["docs", "alpha", "beta", "src", "README.md", "z.txt"]);
    const src = summary.root.children.find((node) => node.name === "src");
    expect(src?.kind === "dir" ? src.children.map((node) => node.name) : []).toEqual(["a.ts", "b.ts"]);
    const alpha = summary.root.children.find((node) => node.name === "alpha");
    expect(alpha?.kind === "dir" ? alpha.children.map((node) => node.name) : []).toEqual(["x.ts"]);
  });

  test("ignores non-Read tool calls", () => {
    const summary = buildReadHeatmap([
      message([
        { name: "Grep", arguments: { path: "src/a.ts" } },
        { name: "read", arguments: { file_path: "b.ts" } },
      ]),
    ], { cwd: "/work/proj", homeDir: "/home/tester" });

    expect(summary).toMatchObject({ totalReads: 1, files: 1, dirs: 0, externalReads: 0, pathlessReads: 0 });
    expect(summary.root.children.map((node) => node.path)).toEqual(["b.ts"]);
  });

  test("returns an empty root for no tree reads", () => {
    const summary = buildReadHeatmap([
      readCall("../outside.ts"),
      readCall(undefined),
    ], { cwd: "/work/proj", homeDir: "/home/tester" });

    expect(summary).toMatchObject({ cwd: "/work/proj", totalReads: 0, files: 0, dirs: 0, externalReads: 1, pathlessReads: 1 });
    expect(summary.root).toEqual({ name: "proj", path: "/work/proj", kind: "dir", total: 0, children: [] });
  });
});
