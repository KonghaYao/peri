import type { Project, Thread } from "../../domain";

// A single scroll coordinate space for headers, sessions and page controls.
// The same rows determine both the rendered height and drag hit testing.
export type SidebarRow = {
  key: string;
  kind: "project" | "thread" | "more";
  id: string;
  project: string;
  title: string;
  top: number;
  height: number;
  next?: string;
  count?: number;
  folded?: boolean;
};
export type Insertion = {
  project: string;
  before?: string;
  // Dropping directly on a folder moves into it, even if it is closed.
  line?: number;
};

export function sidebarRows(
  projects: Project[],
  groups: Map<string, Thread[]>,
  folded: Set<string>,
  expanded: Set<string>,
  compact: boolean,
) {
  const height = compact ? 44 : 40;
  const rows: SidebarRow[] = [];
  let top = 0;
  const push = (item: Omit<SidebarRow, "top" | "key">) => {
    rows.push({ ...item, top, key: item.kind + ":" + item.id });
    top += item.height;
  };
  for (const [index, project] of projects.entries()) {
    const { id, title } = project;
    const threads = groups.get(id) ?? [];
    const closed = folded.has(id);
    push({
      kind: "project", project: id, id, title, height, folded: closed,
      count: threads.length, next: projects[index + 1]?.id,
    });
    if (closed) continue;
    const visible = expanded.has(id) ? threads.length : Math.min(threads.length, 6);
    for (let i = 0; i < visible; i++) {
      const t = threads[i];
      push({
        kind: "thread", id: t.id, title: t.title || "新会话", project: id, height,
        next: threads[i + 1]?.id,
      });
    }
    if (threads.length > 6) {
      push({
        kind: "more", project: id, id, height,
        title: visible < threads.length ? "另有 " + (threads.length - visible) + " 个会话" : "收起列表",
      });
    }
  }
  return rows;
}

export function insertionAt(rows: SidebarRow[], source: SidebarRow, y: number): Insertion | undefined {
  const last = rows.at(-1);
  if (!last || y < 0 || y > last.top + last.height + 12) return;
  const target = rows.find((r) => y < r.top + r.height) ?? last;
  if (source.kind === "project") {
    if (target.project === source.id) return;
    const folder = rows.find((r) => r.kind === "project" && r.id === target.project);
    if (!folder) return;
    const next = rows.find((r) => r.kind === "project" && r.id === folder.next);
    // A child is part of its folder. Never split a folder from its children.
    const above = y < folder.top + folder.height / 2;
    const before = above ? folder.id : folder.next;
    if (before === source.id || before === source.next) return;
    return { project: source.id, before, line: above ? folder.top : next?.top ?? last.top + last.height };
  }
  if (source.kind !== "thread") return;
  if (target.kind !== "thread") {
    if (source.project === target.project && !source.next) return;
    return { project: target.project };
  }
  const above = y < target.top + target.height / 2;
  const before = above ? target.id : target.next;
  if (source.project === target.project && (before === source.id || before === source.next)) return;
  return { project: target.project, before, line: target.top + (above ? 0 : target.height) };
}

export function railWidth(preferred: number, viewport: number) {
  return Math.max(224, Math.min(440, viewport - 540, Math.round(preferred)));
}
