import { cleanup, createAnimatedValue, signal, View, windowSize } from "nsh";
import { setSidebarWidth } from "../../state/workspace";
import { accent, line, tint } from "../shared/controls";
import { beginSidebarDrag, endSidebarDrag } from "./sidebarDrag";
import { railWidth } from "./sidebarOrder";

export function SidebarResize(p: { width: number; preview: (width: number | undefined) => void }) {
  const x = createAnimatedValue(0);
  const dragging = signal(false);
  let initial = 0;
  let origin = 0;
  const clamp = (value: number) => railWidth(value, windowSize().width);
  function cancel() {
    endSidebarDrag(cancel);
    p.preview(undefined);
    dragging.set(false);
    x.set(0);
  }
  cleanup(cancel);
  return (
    <View
      role="adjustable"
      testID="sidebar-resize"
      focusable
      accessibilityLabel="调整侧栏宽度"
      accessibilityHint="左右方向键调整，双击或按 Home 恢复默认宽度"
      accessibilityValue={{ min: 224, max: clamp(440), now: p.width }}
      captureKeys={["ArrowLeft", "ArrowRight", "Home"]}
      onKeyDown={(e) => {
        if (e.key === "ArrowLeft") setSidebarWidth(clamp(p.width - 16));
        if (e.key === "ArrowRight") setSidebarWidth(clamp(p.width + 16));
        if (e.key === "Home") setSidebarWidth(280);
      }}
      onPress={(e) => {
        if (e.clickCount === 2) setSidebarWidth(280);
      }}
      pan={{ x }}
      onPanStart={(e) => {
        beginSidebarDrag(cancel);
        initial = p.width;
        origin = e.origin.x;
        dragging.set(true);
      }}
      onTouchMove={(e) => {
        if (dragging()) p.preview(clamp(initial + e.pageX - origin));
      }}
      onPanEnd={(e) => {
        if (!e.cancelled && dragging()) setSidebarWidth(clamp(initial + e.translation.x));
        cancel();
      }}
      hoverStyle={{ backgroundColor: tint }}
      focusVisibleStyle={{ backgroundColor: tint }}
      style={{
        position: "absolute", top: 0, bottom: 0, right: 0, width: 7,
        cursor: "col-resize", justifyContent: "center", alignItems: "flex-end",
      }}
    >
      <View style={{ height: dragging() ? "100%" : 32, width: 2, backgroundColor: dragging() ? accent : line }} />
    </View>
  );
}
