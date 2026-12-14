import { batch, cleanup, computed, effect, signal, untracked, type ListRef, type ViewRef } from "nsh";
import { leaveHistory, readPage, type History } from "../../chat/history";
import { searchIntent } from "../../chat/navigation";
import { activeThread, current, epoch, histories } from "../../state/workspace";
import type { Message } from "../../domain";

type Match = History & { index: number; total: number; focus: number; excerpt?: string };
type Page = (History & { tailFrom?: number }) | null;
type Side = "older" | "newer";
const limit = 3;

// A null page follows the canonical tail, including live appends. Browsing
// never rewrites that tail, even when a result is thousands of turns away.
export function historyWindow() {
  let id = current(), generation = epoch();
  const empty: Message[] = [];
  const tail = computed(() => histories()[current()]?.messages ?? empty);
  const pages = signal<Page[]>([null]);
  function rows(page: Page): Message[] {
    if (!page) return tail();
    if (page.tailFrom === undefined) return page.messages;
    return page.messages.concat(tail().slice(page.tailFrom));
  }
  function joinTail(page: History): Page {
    // Forward and backward boundaries need not coincide. Replace only the
    // final shared turn and follow local appends from that exact boundary.
    const last = page.messages.at(-1)?.turnId;
    const start = last ? tail().findIndex(m => m.turnId === last) : -1;
    if (start < 0) return { ...page, tailFrom: tail().length };
    const overlap = page.messages.findIndex(m => m.turnId === last);
    return { ...page, messages: page.messages.slice(0, overlap), tailFrom: start };
  }
  const messages = computed(() => {
    const range = pages();
    return range.length === 1 ? rows(range[0]) : range.flatMap(rows);
  });
  const live = () => pages().at(-1) === null || pages().at(-1)?.tailFrom !== undefined;
  const older = () => pages()[0] === null ? histories()[current()]?.older : pages()[0]?.older;
  const newer = () => pages().at(-1)?.newer;
  const topSpace = signal(0);
  const following = signal(true);
  const searching = signal(false);
  const query = signal("");
  const total = signal(0), hit = signal(0);
  const excerpt = signal("");
  const marked = signal<Message | undefined>(undefined);
  const pending = signal<Side | "search" | "">("");
  const error = signal("");
  let list: ListRef | undefined;
  let request: AbortController | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let retry: () => void = () => {};
  let target = 0;
  let positioning = false;
  function position(scroll: () => void) {
    positioning = true;
    scroll();
    // A recycled list keeps estimates for off-screen rows. Align again
    // after the target's first measured layout, ignoring synthetic edges.
    timer = setTimeout(() => {
      scroll();
      positioning = false;
    }, 32);
  }

  function cancel() {
    positioning = false;
    clearTimeout(timer);
    request?.abort();
    request = undefined;
    pending.set("");
    error.set("");
    retry = () => {};
  }
  cleanup(() => {
    cancel();
    leaveHistory(id, generation);
  });

  // Cells are recycled. Read their current item only when a manual load
  // must find a different anchor, without retaining any old message.
  const cells = new Map<() => Message, ViewRef>();
  function cell(item: () => Message) {
    cleanup(() => { cells.delete(item); });
    return (ref: ViewRef) => { cells.set(item, ref); };
  }
  async function offsetOf(row: Message) {
    for (const [item, ref] of cells) {
      if (item() !== row) continue;
      const [bounds, viewport] = await Promise.all([ref.measure(), list?.measure()]);
      if (bounds && viewport && item() === row) return bounds.pagePosition.y - viewport.pagePosition.y;
    }
  }

  async function run(kind: Side | "search", params: object, again: () => void, automatic = false) {
    const controller = new AbortController();
    request = controller;
    pending.set(kind);
    error.set("");
    const valid = () => request === controller && current() === id && epoch() === generation;
    try {
      if (kind === "search") {
        const result = await readPage<Match>("search", id, params, controller);
        if (!valid()) return;
        const { index, total: count, focus } = result;
        if (!Number.isSafeInteger(count) || count < 0 || (count &&
          (!Number.isSafeInteger(index) || index < 0 || index >= count || !Number.isSafeInteger(focus) || !result.messages[focus])))
          throw Error("查找结果无效，请重试");
        batch(() => {
          total.set(count);
          hit.set(target = count ? index : 0);
          excerpt.set(count ? result.excerpt ?? "" : "");
          marked.set(count ? result.messages[focus] : undefined);
          if (count) {
            following.set(false);
            topSpace.set(0);
            pages.set([result]);
          }
        });
        if (count) {
          position(() => list?.scrollToIndex({ index: focus, viewOffset: 12, animated: false }));
        }
      } else {
        const page = await readPage<History>("load", id, params, controller);
        if (!valid()) return;
        const before = kind === "older", range = pages();
        if (!page.messages.length || (page[kind] && page[kind] === (before ? older() : newer())))
          throw Error("历史范围已变化，请重新打开会话");
        // Native estimates change as new rows measure. Carry the reader's
        // exact row and sub-row offset across prepends and opposite eviction.
        const anchor = before || range.length === limit ? await list?.measureScrollPosition() : null;
        if (!valid()) return;
        let row = anchor && messages()[anchor.index];
        let viewOffset = anchor ? -anchor.offset : undefined;
        const evicting = row && range.length === limit && rows(range[before ? limit - 1 : 0]).includes(row);
        if (evicting) {
          if (automatic) return;
          const survivor = before ? rows(range[limit - 2]).at(-1) : rows(range[1])[0];
          row = survivor;
          viewOffset = survivor && await offsetOf(survivor);
          if (!valid()) return;
        }
        const added = before || page.newer ? page : joinTail(page);
        batch(() => {
          topSpace.set(0);
          pages.set(before ? [added, ...range].slice(0, limit) : [...range, added].slice(-limit));
        });
        if (row && viewOffset !== undefined) {
          await list?.measureScrollPosition();
          if (!valid()) return;
          const index = messages().indexOf(row);
          if (index >= 0) list?.scrollToIndex({ index, viewOffset, animated: false });
          // A very short window cannot scroll above zero. Keep just enough
          // room before the first surviving row for its previous position.
          if (evicting && index === 0 && viewOffset > 0) {
            const top = await offsetOf(row);
            if (valid() && top !== undefined && top < viewOffset) topSpace.set(viewOffset - top);
          }
        }
      }
    } catch (e) {
      if (valid()) {
        retry = again;
        error.set(controller.signal.aborted ? "读取超时" : e instanceof Error ? e.message : String(e));
      }
    } finally {
      if (request === controller) {
        request = undefined;
        pending.set("");
      }
    }
  }

  function more(side: Side, automatic = false) {
    const cursor = side === "older" ? older() : newer();
    if (!cursor || positioning || pending() || histories()[id]?.loading) return;
    void run(side, { cursor }, () => more(side), automatic);
  }
  let previousY = 0;
  function scroll(y: number, height: number, extent: number) {
    const delta = y - previousY;
    previousY = y;
    const remaining = extent - height - y;
    following.set(!newer() && remaining < 72);
    // After opposite-edge eviction the list length can stay unchanged.
    // NSH's once-per-length edge callbacks then miss the next page.
    if (!id || error() || extent <= height + 72 || positioning || pending()) return;
    if (delta < 0 && y < height * 1.4) more("older", true);
    if (delta > 0 && remaining < height * 1.4) more("newer", true);
  }
  function locate(index: number, debounce = false) {
    const term = query().trim();
    cancel();
    if (!term) return;
    if (term.length > 4096) {
      error.set("关键词过长，请缩短到 4096 个字符以内。");
      return;
    }
    target = total() ? (index + total()) % total() : 0;
    const next = target;
    const search = () => void run("search", { query: term, index: next }, () => locate(next));
    pending.set("search");
    if (debounce) timer = setTimeout(search, 120);
    else search();
  }
  function change(value: string) {
    query.set(value);
    marked.set(undefined);
    excerpt.set("");
    total.set(0);
    hit.set(0);
    locate(0, true);
  }
  function bottom() {
    cancel();
    topSpace.set(0);
    pages.set([null]);
    following.set(true);
    if (id) position(() => list?.scrollToEnd({ animated: false }));
  }
  let head = tail()[0], wasActive = false;
  effect(() => {
    const next = current(), version = epoch();
    const switched = next !== id || version !== generation;
    const first = tail()[0], active = !!next && activeThread() === next;
    const starting = active && !wasActive;
    wasActive = active;
    if (!switched && first === head && !starting) return;
    head = first;
    untracked(() => {
      if (switched) {
        leaveHistory(id, generation);
        id = next;
        generation = version;
        searching.set(false);
      }
      // The first page may arrive while the user is typing a search.
      if (searching() && query().trim() && (!starting || !histories()[id]?.loaded)) return;
      change("");
      bottom();
    });
  });
  effect(() => {
    const intent = searchIntent();
    if (intent?.id === current()) untracked(() => {
      searchIntent.set(undefined);
      searching.set(true);
      change(intent.query);
    });
  });
  return {
    messages, live, older, newer, topSpace, following, searching, query, total, hit, marked,
    pending, error, excerpt, change, more, scroll, bottom, cell, retry: () => retry(),
    move: (step: number) => locate(target + step),
    attach: (ref: ListRef) => { list = ref; },
  };
}
