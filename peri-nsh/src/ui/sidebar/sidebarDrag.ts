import { cleanup, createAnimatedValue, signal, type Bounds, type PanEvent, type ScrollEvent, type ScrollRef } from "nsh";
import { insertionAt, type SidebarRow, type Insertion } from "./sidebarOrder";

let activeCancel: (() => void) | undefined;
export function dismissSidebarDrag() {
  if (!activeCancel) return false;
  activeCancel();
  return true;
}
export function beginSidebarDrag(cancel: () => void) {
  dismissSidebarDrag();
  activeCancel = cancel;
}
export function endSidebarDrag(cancel: () => void) {
  if (activeCancel === cancel) activeCancel = undefined;
}

// NSH pans own cancellation and the release coordinates. The drop marker is a
// projection of the current pointer, never a provisional edit of project data.
export function sidebarDrag(
  rows: () => SidebarRow[],
  commit: (source: SidebarRow, target: Insertion) => void,
) {
  const y = createAnimatedValue(0);
  let scroll: ScrollRef | undefined;
  let offset = 0;
  let view: Bounds | undefined;
  let pointer: { x: number; y: number } | undefined;
  let timer: ReturnType<typeof setInterval> | undefined;
  const source = signal<SidebarRow | undefined>(undefined);
  const target = signal<Insertion | undefined>(undefined);
  const lookup = () => {
    const item = source();
    if (!view || !pointer || !item) return;
    const { x, y } = pointer;
    if (x < 0 || x > view.size.width || y < 0 || y > view.size.height) return;
    return insertionAt(rows(), item, y + offset);
  };
  function cancel() {
    endSidebarDrag(cancel);
    clearInterval(timer);
    timer = undefined;
    pointer = undefined;
    target.set(undefined);
    source.set(undefined);
    y.set(0);
  }
  cleanup(cancel);
  function track(x: number, y: number) {
    if (!source() || !view) return;
    pointer = { x: x - view.origin.x, y: y - view.origin.y };
    target.set(lookup());
  }
  function autoScroll() {
    if (!pointer || !view || pointer.x < 0 || pointer.x > view.size.width) return;
    const edge = Math.min(view.size.height / 4, 30);
    const delta = pointer.y < edge ? -12 : pointer.y > view.size.height - edge ? 12 : 0;
    if (delta) scroll?.scrollTo({ y: Math.max(0, offset + delta), animated: false });
  }
  return {
    source, target, track, pan: { y },
    ref(node: ScrollRef) { scroll = node; },
    layout(bounds: Bounds) { view = bounds; },
    scrolled(e: ScrollEvent) {
      offset = e.offset.y;
      if (source()) target.set(lookup());
    },
    start(item: SidebarRow, event: PanEvent) {
      beginSidebarDrag(cancel);
      source.set(item);
      track(event.origin.x + event.translation.x, event.origin.y + event.translation.y);
      clearInterval(timer);
      timer = setInterval(autoScroll, 45);
    },
    end(event: PanEvent) {
      const item = source();
      if (!event.cancelled) track(event.origin.x + event.translation.x, event.origin.y + event.translation.y);
      const drop = target();
      cancel();
      if (item && drop && !event.cancelled) commit(item, drop);
    },
  };
}
