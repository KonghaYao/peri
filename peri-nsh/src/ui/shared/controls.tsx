import { Canvas, Path2D, Text, View, type JSX, type ViewStyle } from "nsh";
import { Tooltip } from "nsh/base";
import { glyphs } from "./glyphs";
export type Glyph = keyof typeof glyphs;
// Shared semantic palette. Keep contrast, sizing and roles aligned with docs/standards/nsh.md.
export const ink = "#171717", gray = "#444444", muted = "#676767", line = "#E7E7E7";
export const paper = "#FFFFFF", rail = "#FAFAFA", accent = "#111111", tint = "#EDEDED";
export const danger = "#AA362A", warning = "#85530F";
export const hover = "cursor-pointer hover:bg-[#EEEEEE] active:bg-[#E1E1E1] focus-visible:bg-[#DEDEDE]";
export const row: ViewStyle = { flexDirection: "row", alignItems: "center" };
export const centered: ViewStyle = { ...row, justifyContent: "center" };
export const fill: ViewStyle = { position: "absolute", top: 0, left: 0, right: 0, bottom: 0 };
export const maxWidth: ViewStyle = { width: "100%", maxWidth: 784, alignSelf: "center" };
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
        if (p.name === "mark" || p.name === "square" || p.name === "bolt") {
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
  tip?: boolean;
  font?: number;
  stroke?: number;
}) {
  return (
    <View
      role="button"
      accessibilityLabel={p.name}
      tooltip={p.tip ? (
        <Tooltip style={{ backgroundColor: ink, borderRadius: 7, paddingHorizontal: 9, paddingVertical: 6 }}>
          <Text style={{ color: paper, fontSize: 13 }}>{p.name}</Text>
        </Tooltip>
      ) : undefined}
      disabled={p.disabled}
      onPress={() => {
        if (!p.disabled) p.click();
      }}
      class={p.disabled ? "" : p.color?.toLowerCase() === "#ffffff"
        ? "cursor-pointer hover:opacity-90 active:opacity-80 focus-visible:opacity-90"
        : hover}
      style={{
        ...centered,
        gap: 7,
        borderRadius: 10,
        height: p.height ?? 36,
        width: p.width ?? (p.label || !p.icon ? "auto" : 36),
        paddingHorizontal: p.label ? 10 : 0,
        ...(p.active ? { backgroundColor: tint } : {}),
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
// The two leaves share a stem; the mark works without a downloaded asset.
export function Brand(p: { size?: number }) {
  return (
    <View style={{ ...centered, width: p.size ?? 32, height: p.size ?? 32,
      borderRadius: (p.size ?? 32) * 0.32, backgroundColor: accent }}>
      <Canvas
        style={{width: p.size ?? 32, height: p.size ?? 32, pointerEvents: "none"}}
        draw={(c, { width }) => {
          c.scale(width / 32, width / 32);
          c.fillStyle = "#FFFFFF";
          c.fill(new Path2D("M9 24V14C9 9.6 12.4 7 16.4 7H24C24 12 21.6 16.5 16.1 16.5H12.6V21C12.6 22.7 11.4 24 9 24Z"));
          c.fillStyle = "#D1D1D1";
          c.fill(new Path2D("M14.5 23.8C14.5 20.3 16.1 18.5 19 18.5H22.8C22.6 21.8 20.9 23.8 17.6 23.8Z"));
        }}
      />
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
        borderColor: p.selected ? accent : line,
        maxWidth: 228,
        backgroundColor: p.selected ? tint : rail,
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
