import { Canvas, Path2D, Text, View, type JSX, type ViewStyle } from "nsh";
import { glyphs } from "./glyphs";
export type Glyph = keyof typeof glyphs;
export const ink = "#141414",
  gray = "#646464",
  muted = "#828282",
  line = "#eaeaea";
export const paper = "#fcfcfc",
  hover = "cursor-pointer hover:bg-[#efefef] active:bg-[#e5e5e5] focus-visible:bg-[#e8edf6]";
export const row: ViewStyle = { flexDirection: "row", alignItems: "center" };
export const centered: ViewStyle = { ...row, justifyContent: "center" };
export const fill: ViewStyle = { position: "absolute", top: 0, left: 0, right: 0, bottom: 0 };
export const maxWidth: ViewStyle = { width: "100%", maxWidth: 704, alignSelf: "center" };
export function Icon(p: { name: Glyph; size?: number; color?: string; stroke?: number }) {
  return (
    <Canvas
      style={{ width: p.size ?? 20, height: p.size ?? 20, pointerEvents: "none" }}
      draw={(c, { width }) => {
        c.scale(width / 24, width / 24);
        c.lineCap = "round";
        c.lineJoin = "round";
        c.strokeStyle = p.color ?? ink;
        c.lineWidth = p.stroke ?? 1.7;
        const path = new Path2D(glyphs[p.name]);
        if (p.name === "mark" || p.name === "square") {
          c.fillStyle = p.color ?? ink;
          c.fill(path);
        } else c.stroke(path);
      }}
    />
  );
}
export function Btn(p: {
  name: string;
  click: () => void;
  icon?: Glyph;
  label?: string;
  size?: number;
  color?: string;
  width?: number;
  height?: number;
  style?: ViewStyle;
  children?: JSX.Element;
  active?: boolean;
  disabled?: boolean;
  font?: number;
  stroke?: number;
}) {
  return (
    <View
      role="button"
      accessibilityLabel={p.name}
      disabled={p.disabled}
      onPress={() => {
        if (!p.disabled) p.click();
      }}
      class={p.disabled ? "" : hover}
      style={{
        ...centered,
        gap: 7,
        borderRadius: 22,
        height: p.height ?? 36,
        width: p.width ?? (p.label || !p.icon ? "auto" : 36),
        paddingHorizontal: p.label ? 10 : 0,
        ...(p.active ? { backgroundColor: "#ededed" } : {}),
        opacity: p.disabled ? 0.5 : 1,
        ...p.style,
      }}
    >
      <If when={p.icon}>{(i) => <Icon name={i()} size={p.size} color={p.color} stroke={p.stroke} />}</If>
      <If when={p.label}>
        <Text style={{ fontSize: p.font ?? 14, color: p.color ?? ink, numberOfLines: 1, flexShrink: 1 }}>
          {p.label}
        </Text>
      </If>
      {p.children}
    </View>
  );
}
export function BypassBadge() {
  return (
    <View
      accessibilityLabel="审批模式 Bypass"
      style={{
        ...row,
        gap: 5,
        paddingHorizontal: 7,
        height: 24,
        borderRadius: 12,
        borderWidth: 1,
        borderColor: "#ecd8b8",
        backgroundColor: "#fff8ec",
      }}
    >
      <View style={{ width: 6, height: 6, borderRadius: 3, backgroundColor: "#c77c00" }} />
      <Text style={{ fontSize: 11.5, fontWeight: 550, color: "#8a5a00" }}>Bypass</Text>
    </View>
  );
}

export function Chip(p: { label: string; icon?: Glyph; click: () => void; selected?: boolean }) {
  return (
    <Btn
      icon={p.icon}
      size={16}
      name={p.label}
      label={p.label}
      font={13}
      click={p.click}
      height={32}
      style={{
        borderWidth: 1,
        borderColor: p.selected ? "#bdd3fb" : line,
        maxWidth: 228,
        backgroundColor: p.selected ? "#eaf3ff" : "#f7f7f7",
      }}
    />
  );
}
export function Hint(p: { children: JSX.Element }) {
  return <Text style={{ fontSize: 13, lineHeight: 22, color: gray }}>{p.children}</Text>;
}
export function Empty(p: { icon: Glyph; title: string; detail: string; label?: string; click?: () => void }) {
  return (
    <View class="gap-3 items-center justify-center p-6" style={{ minHeight: 180 }}>
      <Icon name={p.icon} color={muted} size={30} stroke={1.45} />
      <Text style={{ fontSize: 16, fontWeight: 500, color: ink }}>{p.title}</Text>
      <Text style={{ fontSize: 13, lineHeight: 22, color: gray, textAlign: "center" }}>{p.detail}</Text>
      <If when={p.label}>
        <Btn
          name={p.label!}
          label={p.label}
          click={() => p.click?.()}
          style={{ borderWidth: 1, borderColor: line }}
        />
      </If>
    </View>
  );
}
