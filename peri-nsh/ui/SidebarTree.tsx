import { Scroll, Text, View, computed, signal, type ViewRef } from "nsh";
import { openThread } from "../history";
import {
  activeThread, allProjects, compact, current, group, moveSidebarProject, moveSidebarThread,
  navigate, show, sidebarThreads,
} from "../store";
import { accent, Btn, gray, hover, Icon, ink, line, muted, row, tint } from "./controls";
import { adjacent, SidebarMenu } from "./SidebarMenu";
import { sidebarDrag } from "./sidebarDrag";
import { sidebarRows, type Insertion, type SidebarRow } from "./sidebarOrder";

function Row(p: {
  item: SidebarRow;
  drag: ReturnType<typeof sidebarDrag>;
  move: (item: SidebarRow, to: Insertion) => void;
  fold: () => void;
}) {
  const project = () => p.item.kind === "project";
  const active = () => project() ? group() === p.item.id && !current() : current() === p.item.id;
  const running = () => !project() && activeThread() === p.item.id;
  const menu = signal(false);
  const over = signal(false);
  const focus = signal(false);
  let anchor!: ViewRef;
  const target = () => project() && p.drag.target()?.project === p.item.id && p.drag.target()?.line === undefined;
  const selected = () => target() || active();
  const dragging = () => p.drag.source()?.key === p.item.key;
  const controls = () => over() || focus() || compact() || menu() || active();
  const move = (to: Insertion) => {
    menu.set(false);
    p.move(p.item, to);
  };
  const open = () => {
    if (project()) {
      if (p.item.folded) p.fold();
      navigate(p.item.id);
    } else void openThread(p.item.id);
  };
  return (
    <View
      onMouseEnter={() => over.set(true)}
      onMouseLeave={() => over.set(false)}
      onContextMenu={() => menu.set(true)}
      style={{
        ...row, height: p.item.height, paddingLeft: project() ? 0 : 44, paddingRight: 3,
        borderRadius: 8, opacity: dragging() ? 0.48 : 1,
        backgroundColor: target() ? "#D2E9DC" : active() ? tint : over() ? "#EAEFE9" : undefined,
      }}
    >
      <If when={project()}>
        <Btn
          name={(p.item.folded ? "展开 " : "折叠 ") + p.item.title}
          icon={p.item.folded ? "chevron-right" : "chevron-down"}
          width={24} height={28} size={13} color={muted}
          click={p.fold}
        />
      </If>
      <View
        role="button"
        accessibilityLabel={p.item.title}
        testID={project() ? "sidebar-project" : "sidebar-session"}
        accessibilityState={{ selected: active() }}
        accessibilityHint="拖动排序，或按 Alt 加上下方向键移动"
        class="focus-visible:bg-[#D8EDE2]"
        style={{ ...row, height: "100%", flex: 1, gap: 9, borderRadius: 6, cursor: dragging() ? "grabbing" : "grab" }}
        onPress={open}
        onFocus={() => focus.set(true)}
        onBlur={() => focus.set(false)}
        onKeyDown={(e) => {
          if (!e.modifiers.alt || (e.key !== "ArrowUp" && e.key !== "ArrowDown")) return;
          const to = adjacent(p.item, e.key === "ArrowUp" ? -1 : 1);
          if (to) move(to);
        }}
        pan={compact() ? undefined : p.drag.pan}
        onPanStart={(e) => p.drag.start(p.item, e)}
        onTouchMove={(e) => p.drag.track(e.pageX, e.pageY)}
        onPanEnd={p.drag.end}
      >
        <If when={project()} else={
          <View style={{ width: 17, alignItems: "center" }}>
            <If when={running()} else={
              <Icon
                name={over() ? "grip-vertical" : "message-square"}
                color={selected() ? accent : muted} size={14} stroke={over() ? 2.9 : 1.6}
              />
            }>
              <View accessibilityLabel="生成中" style={{ width: 7, height: 7, borderRadius: 4, backgroundColor: accent }} />
            </If>
          </View>
        }>
          <Icon
            name={target() ? "folder-input" : p.item.folded ? "folder" : "folder-open"}
            color={selected() ? accent : gray} size={17}
          />
        </If>
        <Text style={{
          color: selected() ? accent : project() ? ink : gray, fontSize: project() ? 13.8 : 13,
          fontWeight: project() || selected() ? 560 : 400, flex: 1, numberOfLines: 1,
        }}>
          {p.item.title}
        </Text>
      </View>
      <View
        ref={(v) => { anchor = v; }}
        role="button"
        accessibilityLabel={"整理 " + p.item.title}
        onPress={() => menu.update((v) => !v)}
        onFocus={() => focus.set(true)}
        onBlur={() => focus.set(false)}
        class={hover}
        style={{ ...row, justifyContent: "center", width: 28, height: 28, borderRadius: 6 }}
      >
        <If when={controls()} else={
          <If when={project()}>
            <Text style={{ fontSize: 11.5, color: muted }}>{p.item.count}</Text>
          </If>
        }>
          <Icon name="ellipsis" size={16} color={gray} />
        </If>
      </View>
      <If when={menu()}>
        <SidebarMenu item={p.item} anchor={anchor} close={() => menu.set(false)} move={move} />
      </If>
    </View>
  );
}

function toggle(set: Set<string>, id: string) {
  const next = new Set(set);
  if (next.has(id)) next.delete(id);
  else next.add(id);
  return next;
}

export function SidebarTree() {
  const folded = signal(new Set<string>());
  const expanded = signal(new Set<string>());
  const rows = computed(() => sidebarRows(allProjects(), sidebarThreads(), folded(), expanded()));
  function move(item: SidebarRow, to: Insertion) {
    if (item.kind === "project") {
      moveSidebarProject(item.id, to.before);
    } else {
      moveSidebarThread(item.id, to.project, to.before);
      if (folded().has(to.project)) folded.update((set) => toggle(set, to.project));
      if ((sidebarThreads().get(to.project)?.length ?? 0) > 6)
        expanded.update((set) => new Set(set).add(to.project));
    }
  }
  const drag = sidebarDrag(rows, move);
  return (
    <Scroll
      ref={drag.ref}
      role="list"
      accessibilityLabel="项目和会话"
      style={{ flex: 1 }}
      contentStyle={{ paddingHorizontal: 10, paddingBottom: 14 }}
      onLayout={(e) => drag.layout(e.bounds)}
      onScroll={drag.scrolled}
    >
      <View>
        <Each of={rows()} key={(entry) => entry.key}>
          {(entry) => (
            <If when={entry().kind !== "more"} else={
              <View
                role="button"
                accessibilityLabel={entry().title}
                onPress={() => expanded.update((set) => toggle(set, entry().project))}
                style={{ ...row, height: entry().height, paddingLeft: 69, borderRadius: 6 }}
                class={hover}
              >
                <Text style={{ fontSize: 12, color: muted }}>{entry().title}</Text>
              </View>
            }>
              <Row
                item={entry()} drag={drag} move={move}
                fold={() => folded.update((set) => toggle(set, entry().project))}
              />
            </If>
          )}
        </Each>
        <If when={!allProjects().length}>
          <View style={{ padding: 14, borderColor: line, borderWidth: 1, borderRadius: 10, gap: 8 }}>
            <Text style={{ fontSize: 13, color: gray }}>创建项目来整理会话和资料</Text>
            <Btn name="创建第一个项目" icon="folder-plus" label="新建项目" color={accent} click={() => show("project")} />
          </View>
        </If>
        <If when={drag.target()?.line !== undefined}>
          <View
            accessibilityLabel="插入位置"
            testID="sidebar-insertion"
            style={{
              position: "absolute", pointerEvents: "none", left: drag.source()?.kind === "thread" ? 44 : 0,
              right: 3, top: Math.max(0, (drag.target()?.line ?? 0) - 1), height: 2,
              borderRadius: 1, backgroundColor: accent,
            }}
          />
        </If>
      </View>
    </Scroll>
  );
}
