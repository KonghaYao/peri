/** Pure Read-path heatmap aggregation shared by analysis tools and the viewer. */

import { homedir } from "os";
import { posix } from "path";
import type { NormalizedMessage, ToolCall } from "./types.js";

export interface ReadHeatmapFileNode {
  name: string;
  path: string;
  kind: "file";
  count: number;
}

export interface ReadHeatmapDirNode {
  name: string;
  path: string;
  kind: "dir";
  total: number;
  children: ReadHeatmapNode[];
}

export type ReadHeatmapNode = ReadHeatmapFileNode | ReadHeatmapDirNode;

export interface ReadHeatmapOptions {
  cwd: string;
  /** Overrides ~ expansion; defaults to the current user's home directory. */
  homeDir?: string;
  /** cwd-relative POSIX file paths from the real filesystem; unread files get count 0. */
  files?: Iterable<string>;
}

export interface ReadHeatmapSummary {
  cwd: string;
  root: ReadHeatmapDirNode;
  /** Reads that entered the tree. External and pathless reads are counted separately. */
  totalReads: number;
  /** File nodes with at least one Read. */
  files: number;
  /** File nodes found on disk but with zero Reads. */
  unreadFiles: number;
  totalFiles: number;
  /** Directory nodes below the root. */
  dirs: number;
  externalReads: number;
  pathlessReads: number;
  /** Reads successfully remapped from `.worktrees/<name>/` to a repo-relative path. */
  worktreeReads: number;
  /** Distinct worktree names seen in Read paths, including worktree-root-only reads. */
  worktrees: number;
}

interface MutableDir {
  name: string;
  path: string;
  total: number;
  dirs: Map<string, MutableDir>;
  files: Map<string, number>;
}

const READ_PATH_KEYS = ["file_path", "path", "filePath"] as const;

function expandHome(value: string, homeDir: string): string {
  if (value === "~") return homeDir;
  if (value.startsWith("~/")) return posix.join(homeDir, value.slice(2));
  return value;
}

function normalizeCwd(cwd: string, homeDir: string): string {
  const expanded = expandHome(cwd.trim(), homeDir);
  if (!posix.isAbsolute(expanded)) throw new Error("cwd must be an absolute path");
  return posix.normalize(expanded);
}

/** Returns undefined for non-Read calls, null when a Read call has no usable string path. */
function readPathOf(call: ToolCall): string | null | undefined {
  if (call.name.toLowerCase() !== "read") return undefined;
  const args = call.arguments;
  if (args === null || typeof args !== "object" || Array.isArray(args)) return null;
  const record = args as Record<string, unknown>;
  for (const key of READ_PATH_KEYS) {
    const value = record[key];
    if (typeof value === "string" && value.trim() !== "") return value;
  }
  return null;
}

type ResolvedReadPath = { kind: "file"; path: string } | { kind: "external" } | { kind: "pathless" };

/** Resolve a raw Read path against cwd and drop reads that cannot name a file inside cwd. */
function resolveReadPath(rawPath: string, cwd: string, homeDir: string): ResolvedReadPath {
  const trimmed = rawPath.trim();
  if (trimmed === "") return { kind: "pathless" };
  const expanded = expandHome(trimmed, homeDir);
  const absolute = posix.isAbsolute(expanded) ? expanded : posix.join(cwd, expanded);
  const resolved = posix.normalize(absolute);
  const relative = posix.relative(cwd, resolved);
  if (relative === "") return { kind: "pathless" };
  if (relative === ".." || relative.startsWith("../")) return { kind: "external" };
  return { kind: "file", path: relative };
}

interface ConvergedWorktreePath {
  /** null when the path names a worktree directory rather than a file. */
  path: string | null;
  worktrees: string[];
}

/**
 * Collapse `.worktrees/<name>/` prefixes into repo-relative paths.
 *
 * Segments must match exactly, so `.worktrees-other/` is untouched. Nested
 * prefixes are collapsed repeatedly. A worktree root (`.worktrees/<name>`)
 * resolves to null and is counted as pathless by the caller.
 */
function convergeWorktreePath(relative: string): ConvergedWorktreePath {
  let current = relative;
  const worktrees: string[] = [];
  while (true) {
    const parts = current.split("/").filter((part) => part !== "");
    if (parts[0] !== ".worktrees" || parts.length < 2) break;
    worktrees.push(parts[1]);
    if (parts.length === 2) return { path: null, worktrees };
    current = parts.slice(2).join("/");
  }
  return { path: current, worktrees };
}

/** Defensively normalize a filesystem path before adding it as a zero-count file. */
function normalizeListedFile(path: string): string | null {
  const trimmed = path.trim();
  if (trimmed === "" || posix.isAbsolute(trimmed)) return null;
  const normalized = posix.normalize(trimmed);
  if (normalized === "" || normalized === ".") return null;
  if (normalized === ".." || normalized.startsWith("../")) return null;
  return normalized;
}

function createDir(name: string, path: string): MutableDir {
  return { name, path, total: 0, dirs: new Map(), files: new Map() };
}

function compareNodes(left: ReadHeatmapNode, right: ReadHeatmapNode): number {
  if (left.kind !== right.kind) return left.kind === "dir" ? -1 : 1;
  if (left.kind === "dir" && right.kind === "dir" && left.total !== right.total) return right.total - left.total;
  if (left.kind === "file" && right.kind === "file" && left.count !== right.count) return right.count - left.count;
  return left.name < right.name ? -1 : left.name > right.name ? 1 : 0;
}

function finalizeDir(dir: MutableDir, isRoot = false): ReadHeatmapDirNode {
  const children: ReadHeatmapNode[] = [];
  for (const child of dir.dirs.values()) children.push(finalizeDir(child));
  for (const [name, count] of dir.files) {
    children.push({ name, path: isRoot ? name : `${dir.path}/${name}`, kind: "file", count });
  }
  children.sort(compareNodes);
  return { name: dir.name, path: dir.path, kind: "dir", total: dir.total, children };
}

function buildTree(counts: Map<string, number>, cwd: string): ReadHeatmapDirNode {
  const root = createDir(posix.basename(cwd) || cwd, cwd);
  const dirPaths = new Set<string>();
  for (const path of counts.keys()) {
    let index = path.lastIndexOf("/");
    while (index > 0) {
      dirPaths.add(path.slice(0, index));
      index = path.lastIndexOf("/", index - 1);
    }
  }
  for (const [path, count] of counts) {
    const parts = path.split("/");
    // A path that is also a prefix of another read is represented as a directory.
    const asDirectory = dirPaths.has(path);
    let dir = root;
    dir.total += count;
    let prefix = "";
    const limit = asDirectory ? parts.length : parts.length - 1;
    for (let i = 0; i < limit; i++) {
      prefix = prefix === "" ? parts[i] : `${prefix}/${parts[i]}`;
      let child = dir.dirs.get(parts[i]);
      if (!child) {
        child = createDir(parts[i], prefix);
        dir.dirs.set(parts[i], child);
      }
      child.total += count;
      dir = child;
    }
    if (!asDirectory) {
      const name = parts[parts.length - 1];
      dir.files.set(name, (dir.files.get(name) ?? 0) + count);
    }
  }
  return finalizeDir(root, true);
}

function countFileNodes(node: ReadHeatmapDirNode): { read: number; unread: number } {
  const counts = { read: 0, unread: 0 };
  for (const child of node.children) {
    if (child.kind === "file") {
      if (child.count > 0) counts.read++;
      else counts.unread++;
    } else {
      const nested = countFileNodes(child);
      counts.read += nested.read;
      counts.unread += nested.unread;
    }
  }
  return counts;
}

function countDirs(node: ReadHeatmapDirNode): number {
  let dirs = 0;
  for (const child of node.children) {
    if (child.kind === "dir") {
      dirs++;
      dirs += countDirs(child);
    }
  }
  return dirs;
}

/**
 * Aggregate Read calls into a cwd-aligned tree.
 *
 * Reads must resolve to a file inside cwd. Absolute paths outside cwd and relative
 * paths that escape it count as external; calls without a usable string path count
 * as pathless. `.worktrees/<name>/` prefixes are collapsed into repo-relative paths
 * before aggregation, and worktree roots count as pathless. Files supplied through
 * `options.files` are added with count 0 without increasing directory totals. Only
 * tree reads contribute to totalReads, files and dirs.
 */
export function buildReadHeatmap(messages: Iterable<NormalizedMessage>, options: ReadHeatmapOptions): ReadHeatmapSummary {
  const homeDir = options.homeDir ?? homedir();
  const cwd = normalizeCwd(options.cwd, homeDir);
  const counts = new Map<string, number>();
  const worktrees = new Set<string>();
  let externalReads = 0;
  let pathlessReads = 0;
  let worktreeReads = 0;

  for (const message of messages) {
    for (const call of message.calls) {
      const rawPath = readPathOf(call);
      if (rawPath === undefined) continue;
      if (rawPath === null) {
        pathlessReads++;
        continue;
      }
      const resolved = resolveReadPath(rawPath, cwd, homeDir);
      if (resolved.kind === "external") {
        externalReads++;
      } else if (resolved.kind === "pathless") {
        pathlessReads++;
      } else {
        const converged = convergeWorktreePath(resolved.path);
        for (const name of converged.worktrees) worktrees.add(name);
        if (converged.path === null) {
          pathlessReads++;
          continue;
        }
        if (converged.worktrees.length > 0) worktreeReads++;
        counts.set(converged.path, (counts.get(converged.path) ?? 0) + 1);
      }
    }
  }

  const allFiles = new Map(counts);
  if (options.files) {
    for (const path of options.files) {
      const normalized = normalizeListedFile(path);
      if (normalized !== null && !allFiles.has(normalized)) allFiles.set(normalized, 0);
    }
  }

  const root = buildTree(allFiles, cwd);
  const fileCounts = countFileNodes(root);
  return {
    cwd,
    root,
    totalReads: root.total,
    files: fileCounts.read,
    unreadFiles: fileCounts.unread,
    totalFiles: fileCounts.read + fileCounts.unread,
    dirs: countDirs(root),
    externalReads,
    pathlessReads,
    worktreeReads,
    worktrees: worktrees.size,
  };
}
