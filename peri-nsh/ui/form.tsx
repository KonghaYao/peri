import { Text, View, type JSX } from "nsh";
import { Input } from "nsh/base";
import { Btn, Icon, gray, hover, ink, line, muted, row, type Glyph } from "./controls";
export function Action(p: {
  label: string;
  detail?: string;
  on: () => void;
  icon?: Glyph;
  selected?: boolean;
  danger?: boolean;
  disabled?: boolean;
}) {
  return (
    <View
      role="button"
      accessibilityLabel={p.label}
      class={p.disabled ? "" : hover}
      disabled={p.disabled}
      onPress={() => {
        if (!p.disabled) p.on();
      }}
      style={{
        ...row,
        borderRadius: 13,
        gap: 12,
        paddingHorizontal: 12,
        minHeight: 46,
        paddingVertical: 10,
        opacity: p.disabled ? 0.55 : 1,
        ...(p.selected ? { backgroundColor: "#f1f5fc" } : {}),
      }}
    >
      <If when={p.icon}>{(name) => <Icon name={name()} color={p.danger ? "#b52b22" : ink} size={19} />}</If>
      <View style={{ flex: 1, gap: 4 }}>
        <Text style={{ fontSize: 15.7, color: p.danger ? "#b52b22" : ink, lineHeight: 21, numberOfLines: 2 }}>
          {p.label}
        </Text>
        <If when={p.detail}>
          <Text style={{ fontSize: 13.5, lineHeight: 20, color: gray, numberOfLines: 3 }}>{p.detail}</Text>
        </If>
      </View>
      <If when={p.selected}>
        <Icon name="check" color="#2069d0" size={17} />
      </If>
    </View>
  );
}
export function Field(p: {
  label: string;
  value: string;
  set: (s: string) => void;
  placeholder?: string;
  multiline?: boolean;
  masked?: boolean;
  autoFocus?: boolean;
  submit?: () => void;
}) {
  return (
    <View style={{ marginHorizontal: 8, gap: 6, marginVertical: 5 }}>
      <Text style={{ color: gray, fontSize: 13.5 }}>{p.label}</Text>
      <Input
        accessibilityLabel={p.label}
        value={p.value}
        placeholder={p.placeholder}
        onChange={(e) => p.set(e.value)}
        autoFocus={p.autoFocus}
        autoCorrect={false}
        masked={p.masked}
        onSubmit={() => p.submit?.()}
        multiline={p.multiline}
        class="focus:border-[#9a9a9a]"
        style={{
          color: ink,
          fontSize: 16,
          borderWidth: 1,
          borderColor: "#dddddd",
          borderRadius: 12,
          backgroundColor: "#fcfcfc",
          paddingHorizontal: 12,
          paddingVertical: 10,
          placeholderColor: "#969696",
          height: p.multiline ? 126 : 46,
          textAlignVertical: p.multiline ? "top" : "center",
        }}
      />
    </View>
  );
}
export function Primary(p: { label: string; on: () => void; disabled?: boolean; danger?: boolean }) {
  return (
    <Btn
      name={p.label}
      label={p.label}
      click={p.on}
      disabled={p.disabled}
      height={44}
      color="#ffffff"
      style={{
        marginHorizontal: 8,
        marginTop: 10,
        borderRadius: 14,
        backgroundColor: p.danger ? "#bd3833" : ink,
      }}
    />
  );
}
export function Section(p: { title: string }) {
  return (
    <Text
      style={{ fontSize: 13, fontWeight: 500, color: muted, paddingLeft: 12, marginTop: 15, marginBottom: 5 }}
    >
      {p.title}
    </Text>
  );
}
export function Explain(p: { children: JSX.Element }) {
  return (
    <Text style={{ fontSize: 14, lineHeight: 22, color: gray, marginVertical: 7, marginHorizontal: 10 }}>
      {p.children}
    </Text>
  );
}
export function Rule() {
  return <View style={{ height: 1, backgroundColor: line, marginVertical: 6, marginHorizontal: 9 }} />;
}
