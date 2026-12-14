import { Text, View, signal, windowSize } from "nsh";
import {
  allProjects,
  current,
  data,
  dotActive,
  group,
  navigate,
  ready,
  sidebarWidth,
  toggleSide,
} from "../../state/workspace";
import { compact, show } from "../../state/shell";
import { miniMode } from "../../state/connection";
import { openDot } from "../../chat/dot";
import {
  Btn,
  Icon,
  accent,
  centered,
  gray,
  hover,
  ink,
  line,
  muted,
  rail,
  row,
  tint,
  type Glyph,
} from "../shared/controls";
import { SidebarTree } from "./SidebarTree";
import { SidebarResize } from "./SidebarResize";
import { railWidth } from "./sidebarOrder";

export { dismissSidebarDrag } from "./sidebarDrag";

export function shortcut() {
  const project = group() || data().lastProject || allProjects()[0]?.id;
  if (project && allProjects().some((entry) => entry.id === project)) navigate(project);
  else show("project");
}

function Link(p: { icon: Glyph; title: string; label: string; click: () => void; selected?: boolean }) {
  return (
    <View
      role="button"
      accessibilityLabel={p.label}
      accessibilityState={{ selected: p.selected }}
      onPress={p.click}
      class={hover}
      style={{
        ...row, height: compact() ? 44 : 40, gap: 9, borderRadius: 9, paddingHorizontal: 11,
        backgroundColor: p.selected ? tint : undefined,
      }}
    >
      <Icon name={p.icon} size={19} color={ink} />
      <Text style={{ color: p.selected ? ink : gray, fontSize: 15, fontWeight: p.selected ? 550 : 400, flex: 1 }}>
        {p.title}
      </Text>
    </View>
  );
}

function RailButton(p: { name: string; icon: Glyph; color?: string; size?: number; click: () => void }) {
  const side = () => compact() ? 44 : 36;
  return <Btn tip name={p.name} icon={p.icon} color={p.color ?? muted} size={p.size ?? 20}
    width={side()} height={side()} click={p.click} />;
}

function Footer() {
  const label = () => !ready() ? "服务未连接" : miniMode() === "managed" ? "本机托管" : miniMode() === "external" ? "外部服务" : "已连接";
  const name = () => data().profile.trim() || "本地用户";
  return (
    <View style={{ ...row, paddingHorizontal: 8, paddingVertical: 7, gap: 3 }}>
      <View
        role="button"
        accessibilityLabel="个人设置"
        onPress={() => show("profile")}
        class={hover}
        style={{ ...row, height: 54, paddingHorizontal: 10, gap: 10, flex: 1, borderRadius: 10 }}
      >
        <View style={{ ...centered, width: 30, height: 30, borderRadius: 15, backgroundColor: "#F4D9E6" }}>
          <Text style={{ color: "#7B3657", fontSize: 14 }}>{Array.from(name())[0].toUpperCase()}</Text>
        </View>
        <View style={{ flex: 1, gap: 2 }}>
          <Text style={{ fontSize: 14, color: ink, numberOfLines: 1 }}>{name()}</Text>
          <Text style={{ fontSize: 12, color: muted, numberOfLines: 1 }}>Mini · {label()}</Text>
        </View>
      </View>
      <RailButton name="连接设置" click={() => show("connect")} icon="settings" size={19} color={gray} />
    </View>
  );
}

export function Sidebar() {
  const preview = signal<number | undefined>(undefined);
  const width = () => compact()
    ? Math.min(324, windowSize().width - 40)
    : railWidth(preview() ?? sidebarWidth(), windowSize().width);
  return (
    <View
      role="navigation"
      testID="sidebar"
      accessibilityLabel="工作台侧栏"
      style={{ backgroundColor: rail, width: width(), height: "100%", borderRightWidth: 1, borderColor: line }}
    >
      <View style={{ ...row, height: 54, paddingHorizontal: 9, gap: 3 }}>
        <Btn name="更多" click={() => show("more")} style={{ paddingHorizontal: 9, gap: 6 }}>
          <Text style={{ fontSize: 21, fontWeight: 700, color: ink, letterSpacing: -0.6 }}>Peri</Text>
          <Icon name="chevron-down" size={15} color={muted} />
        </Btn>
        <View style={{ flex: 1 }} />
        <RailButton name="搜索会话" icon="search" click={() => show("search")} />
        <RailButton name="收起侧栏" icon="panel-left" click={toggleSide} />
      </View>
      <View style={{ paddingHorizontal: 8 }}>
        <Link title="新聊天" label="新建会话" icon="square-pen" click={shortcut} />
        <Link title="dot 助手" label="dot" icon="dot" selected={dotActive()} click={() => void openDot()} />
      </View>
      <View style={{ height: 1, backgroundColor: line, marginTop: 6, marginHorizontal: 12 }} />
      <View style={{ ...row, paddingLeft: 19, paddingRight: 10, height: 44, marginTop: 9 }}>
        <Text role="header" style={{ flex: 1, fontSize: 14, fontWeight: 500, color: muted }}>项目</Text>
        <If when={current()}>
          <RailButton name="会话工具" icon="plug" size={17} click={() => show("tools")} />
        </If>
        <RailButton name="资料空间" icon="library" size={17} click={() => show("libraries")} />
        <RailButton name="新建项目" icon="folder-plus" size={18} click={() => show("project")} />
      </View>
      <SidebarTree />
      <Footer />
      <If when={!compact()}>
        <SidebarResize width={width()} preview={preview.set} />
      </If>
    </View>
  );
}

export function Topbar() {
  return (
    <View style={{ height: 46, ...row, paddingHorizontal: 9, gap: 7 }}>
      <RailButton name="打开侧栏" icon="panel-left" color={gray} click={toggleSide} />
      <Text style={{ fontSize: 18, fontWeight: 670, letterSpacing: -0.4, color: ink, flex: 1 }}>Peri</Text>
      <RailButton name="搜索聊天" icon="search" color={gray} click={() => show("search")} />
      <RailButton name="新建会话" icon="square-pen" color={accent} click={shortcut} />
    </View>
  );
}
