import { Text, View, signal, platform, windowSize } from "nsh";
import {
  allProjects, compact, current, data, dotActive, group, miniMode, navigate, ready,
  show, sidebarWidth, toggleSide,
} from "../store";
import { openDot } from "../dot";
import { Brand, Btn, Icon, accent, gray, hover, ink, line, muted, paper, rail, row, tint, type Glyph } from "./controls";
import { SidebarTree } from "./SidebarTree";
import { SidebarResize } from "./SidebarResize";
import { railWidth } from "./sidebarOrder";
export { dismissSidebarDrag } from "./sidebarDrag";

export function shortcut() {
  const project = group() || data().lastProject || allProjects()[0]?.id;
  if (project && allProjects().some((entry) => entry.id === project)) navigate(project);
  else show("project");
}

function Link(p: { icon: Glyph; title: string; label?: string; click: () => void; selected?: boolean; hint?: string }) {
  return (
    <View
      role="button"
      accessibilityLabel={p.label ?? p.title}
      onPress={p.click}
      class={hover}
      style={{
        ...row, height: 37, gap: 10, borderRadius: 8, paddingHorizontal: 11,
        backgroundColor: p.selected ? tint : undefined,
      }}
    >
      <Icon name={p.icon} size={17} color={p.selected ? accent : gray} />
      <Text style={{ color: p.selected ? accent : ink, fontSize: 13.7, fontWeight: 500, flex: 1 }}>
        {p.title}
      </Text>
      <If when={p.hint}>
        <Text style={{ color: muted, fontSize: 11.5 }}>{p.hint}</Text>
      </If>
    </View>
  );
}

function Footer() {
  const label = () => !ready() ? "服务未连接" : miniMode() === "managed" ? "本机托管" : miniMode() === "external" ? "外部服务" : "已连接";
  return (
    <View style={{ paddingHorizontal: 10, paddingBottom: 8 }}>
      <View style={{ height: 1, backgroundColor: line, marginHorizontal: 6, marginBottom: 6 }} />
      <View style={{ ...row, gap: 3, paddingRight: 3 }}>
        <View
          role="button"
          accessibilityLabel="连接设置"
          onPress={() => show("connect")}
          class={hover}
          style={{ ...row, height: 50, paddingHorizontal: 10, gap: 10, flex: 1, borderRadius: 9 }}
        >
          <View style={{ backgroundColor: ready() ? accent : muted, width: 7, height: 7, borderRadius: 4 }} />
          <View style={{ flex: 1, gap: 2 }}>
            <Text style={{ fontSize: 13.3, color: ink, fontWeight: 560, numberOfLines: 1 }}>Peri Mini</Text>
            <Text style={{ fontSize: 11.8, color: muted, numberOfLines: 1 }}>{label()}</Text>
          </View>
        </View>
        <Btn name="个人设置" click={() => show("profile")} icon="settings" size={18} color={gray} />
      </View>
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
      <View style={{ ...row, height: 70, paddingLeft: 20, paddingRight: 13, gap: 10 }}>
        <Brand size={30} />
        <Text style={{ fontSize: 21, fontWeight: 700, color: ink, letterSpacing: -0.65, flex: 1 }}>Peri</Text>
        <Btn click={toggleSide} name="收起侧栏" icon="panel-left" color={muted} size={18} />
      </View>
      <View style={{ paddingHorizontal: 12, gap: 2 }}>
        <View
          role="button"
          accessibilityLabel="新建会话"
          onPress={shortcut}
          class="cursor-pointer hover:opacity-80 active:opacity-70 focus-visible:opacity-80"
          style={{
            ...row, height: 39, marginBottom: 5, paddingHorizontal: 11, gap: 10, borderWidth: 1,
            borderColor: "#DDE4DD", backgroundColor: paper, borderRadius: 10, boxShadow: "0px 1px 3px #15261B0A",
          }}
        >
          <Icon name="square-pen" size={17} color={accent} />
          <Text style={{ flex: 1, color: ink, fontSize: 13.8, fontWeight: 570 }}>新建会话</Text>
          <Icon name="plus" size={15} color={muted} />
        </View>
        <Link title="搜索会话" icon="search" click={() => show("search")} hint={platform.os === "macos" ? "⌘ K" : platform.os === "web" ? undefined : "Ctrl K"} />
        <Link title="dot 助手" label="dot" icon="dot" selected={dotActive()} click={() => void openDot()} />
        <Link title="资料空间" icon="library" click={() => show("libraries")} />
        <If when={current()}>
          <Link title="会话工具" icon="plug" click={() => show("tools")} />
        </If>
        <Link title="更多" icon="layout-grid" click={() => show("more")} />
      </View>
      <View style={{ ...row, paddingLeft: 22, paddingRight: 14, height: 42, marginTop: 13 }}>
        <Text role="header" style={{ flex: 1, fontSize: 12.2, fontWeight: 570, color: muted }}>项目与会话</Text>
        <Btn name="新建项目" icon="folder-plus" color={muted} size={17} click={() => show("project")} />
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
      <Btn name="打开侧栏" icon="panel-left" color={gray} click={toggleSide} />
      <Brand size={22} />
      <Text style={{ fontSize: 16, fontWeight: 660, letterSpacing: -0.4, color: ink, flex: 1 }}>Peri</Text>
      <Btn name="搜索聊天" icon="search" color={gray} click={() => show("search")} />
      <Btn name="新建会话" icon="square-pen" color={accent} click={shortcut} />
    </View>
  );
}
