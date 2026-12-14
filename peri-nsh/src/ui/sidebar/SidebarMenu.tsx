import { Overlay, Scroll, Text, View, windowSize, type ViewRef } from "nsh";
import { allProjects } from "../../state/workspace";
import { sidebarThreads } from "../../state/sessions";
import { gray, hover, Icon, ink, line, muted, paper, row, type Glyph } from "../shared/controls";
import type { Insertion, SidebarRow } from "./sidebarOrder";

export function adjacent(item: SidebarRow, direction: -1 | 1): Insertion | undefined {
  const siblings = item.kind === "project" ? allProjects() : sidebarThreads().get(item.project) ?? [];
  const i = siblings.findIndex((s) => s.id === item.id);
  if (i < 0 || !siblings[i + direction]) return;
  return { project: item.project, before: siblings[direction < 0 ? i - 1 : i + 2]?.id };
}

function Action(p: { title: string; icon: Glyph; click: () => void; disabled?: boolean }) {
  return (
    <View
      role="menuitem"
      accessibilityLabel={p.title}
      disabled={p.disabled}
      onPress={p.click}
      class={p.disabled ? "" : hover}
      style={{ ...row, borderRadius: 7, height: 38, gap: 9, paddingHorizontal: 9, opacity: p.disabled ? 0.4 : 1 }}
    >
      <Icon name={p.icon} size={15} color={gray} />
      <Text style={{ fontSize: 14, flex: 1, numberOfLines: 1, color: ink }}>{p.title}</Text>
    </View>
  );
}

export function SidebarMenu(p: {
  item: SidebarRow;
  anchor: ViewRef;
  close: () => void;
  move: (target: Insertion) => void;
}) {
  const shift = (direction: -1 | 1) => {
    const target = adjacent(p.item, direction);
    if (target) p.move(target);
  };
  return (
    <Overlay
      anchor={p.anchor}
      placement="bottom"
      align="end"
      offset={3}
      margin={10}
      onPressOutside={p.close}
      onCancel={p.close}
      role="menu"
      accessibilityLabel={"移动 " + p.item.title}
      style={{
        width: 206, padding: 5, borderRadius: 12, borderWidth: 1, borderColor: line,
        backgroundColor: paper, boxShadow: "0px 6px 22px #0000001A",
      }}
    >
      <Action title="上移" icon="arrow-up" disabled={!adjacent(p.item, -1)} click={() => shift(-1)} />
      <Action title="下移" icon="arrow-down" disabled={!adjacent(p.item, 1)} click={() => shift(1)} />
      <If when={p.item.kind === "thread" && allProjects().length > 1}>
        <View style={{ marginHorizontal: 8, marginTop: 5, paddingTop: 10, borderTopWidth: 1, borderColor: line }}>
          <Text style={{ color: muted, fontSize: 12, marginBottom: 4 }}>移到项目</Text>
        </View>
        <Scroll style={{ maxHeight: Math.min(204, windowSize().height * 0.34) }}>
          <Each of={allProjects().filter((project) => project.id !== p.item.project)} key={(v) => v.id}>
            {(v) => (
              <Action
                title={v().title}
                icon="folder-input"
                click={() => p.move({ project: v().id })}
              />
            )}
          </Each>
        </Scroll>
      </If>
    </Overlay>
  );
}
