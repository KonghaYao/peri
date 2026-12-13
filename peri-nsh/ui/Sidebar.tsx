import { Scroll, Text, View, signal, windowSize } from "nsh";
import {
  allProjects,
  group,
  compact,
  current,
  data,
  dotActive,
  navigate,
  previews,
  recents,
  show,
  toggleSide,
  unassigned,
} from "../store";
import { openThread } from "../history";
import { openDot } from "../dot";
import { web } from "../api";
import { Btn, Icon, gray, hover, ink, muted, paper, row, type Glyph } from "./controls";
function Item(p: {
  icon?: Glyph;
  title: string;
  click: () => void;
  selected?: boolean;
  sub?: boolean;
  height?: number;
}) {
  return (
    <View
      role="button"
      accessibilityLabel={p.title}
      class={hover}
      onPress={p.click}
      style={{
        ...row,
        backgroundColor: p.selected ? "#ededed" : undefined,
        gap: 8,
        paddingLeft: p.sub ? 38 : p.icon ? 12 : 11,
        paddingRight: 9,
        borderRadius: 9,
        height: p.height ?? 41.05,
      }}
    >
      <If when={p.icon}>{(name) => <Icon name={name()} size={20} color={p.selected ? ink : "#414141"} />}</If>
      <Text
        style={{
          color: p.selected ? ink : "#454545",
          fontSize: 14.6,
          letterSpacing: 0.07,
          flex: 1,
          numberOfLines: 1,
        }}
      >
        {p.title}
      </Text>
    </View>
  );
}
function Heading(p: { title: string; add?: boolean }) {
  return (
    <View style={{ ...row, marginTop: 22, height: 43, paddingLeft: 11, paddingRight: 2 }}>
      <Text style={{ flex: 1, color: muted, fontSize: 14.4, fontWeight: 500 }}>{p.title}</Text>
      <If when={p.add}>
        <Btn name="新建项目" icon="folder-plus" color={muted} size={17} click={() => show("project")} />
      </If>
    </View>
  );
}
export function Sidebar() {
  const counts = signal(20);
  const width = () =>
    compact()
      ? Math.min(324, windowSize().width - 40)
      : Math.min(331, Math.round(windowSize().width * 0.255));
  return (
    <View
      style={{
        backgroundColor: paper,
        width: width(),
        height: "100%",
        borderRightWidth: 1,
        borderColor: "#f0f0f0",
      }}
    >
      <View style={{ ...row, height: 45, paddingHorizontal: 11, gap: 10 }}>
        <If
          when={web}
          else={
            <Btn
              click={() => show("connect")}
              name="Peri 连接"
              style={{ gap: 9, paddingLeft: 5, paddingRight: 7, borderRadius: 9 }}
            >
              <Text style={{ fontSize: 19, fontWeight: 650, color: "#090909", letterSpacing: -0.4 }}>Peri</Text>
              <Icon name="chevron-down" color={muted} size={15} />
            </Btn>
          }
        >
          <View style={{ ...row, gap: 9, paddingLeft: 5 }}>
            <Text style={{ fontSize: 19, fontWeight: 650, color: "#090909", letterSpacing: -0.4 }}>Peri</Text>
          </View>
        </If>
        <View style={{ flex: 1 }} />
        <Btn click={() => show("search")} name="搜索聊天" icon="search" color={muted} size={21} />
        <Btn click={toggleSide} name="收起侧栏" icon="panel-left" color={muted} size={21} />
      </View>
      <Scroll
        style={{ flex: 1 }}
        contentStyle={{ paddingLeft: 5, paddingRight: 18, paddingTop: 14, paddingBottom: 18 }}
      >
        <Item title="dot" icon="dot" height={40} selected={dotActive()} click={() => void openDot()} />
        <Item title="资料空间" icon="files" height={40} click={() => show("libraries")} />
        <Item title="MCP 服务器" icon="plug" height={40} click={() => show("mcp")} />
        <Item title="更多" icon="layout-grid" height={40} click={() => show("more")} />
        <Heading title="最近" />
        <View style={{ height: 3 }} />
        <Each of={recents().slice(0, counts())} key={(t) => t.id}>
          {(t) => <Item title={t().title} selected={current() === t().id} click={() => openThread(t().id)} />}
        </Each>
        <If when={recents().length > counts()}>
          <Item title="查看更多" click={() => counts.update((n) => n + 20)} />
        </If>
        <If when={unassigned().length}>
          <Heading title="未归属" />
          <View style={{ height: 3 }} />
          <Each of={unassigned().slice(0, counts())} key={(t) => t.id}>
            {(t) => <Item title={t().title} selected={current() === t().id} click={() => openThread(t().id)} />}
          </Each>
        </If>
        <Heading title="项目" add />
        <View style={{ height: 3 }} />
        <Each of={allProjects()} key={(p) => p.id}>
          {(p) => {
            const active = () => group() === p().id;
            const fold = signal(false);
            return (
              <View>
                <Item
                  icon={active() ? "folder-open" : "folder"}
                  title={p().title}
                  selected={active() && !current()}
                  click={() => {
                    if (active() && !current()) fold.update((v) => !v);
                    else {
                      fold.set(false);
                      navigate(p().id);
                    }
                  }}
                />
                <If when={!fold()}>
                  <Each of={previews().get(p().id) ?? []} key={(t) => t.id}>
                    {(t) => (
                      <Item
                        sub
                        selected={current() === t().id}
                        title={t().title}
                        click={() => openThread(t().id)}
                      />
                    )}
                  </Each>
                </If>
              </View>
            );
          }}
        </Each>
        <Item title="新建项目" icon="folder-plus" click={() => show("project")} />
      </Scroll>
      <View style={{ height: 1 }}>
        <View
          style={{
            position: "absolute",
            left: 0,
            right: 0,
            bottom: 0,
            height: 19,
            backgroundImage: "linear-gradient(180deg, #fcfcfc00, #fcfcfc)",
            pointerEvents: "none",
          }}
        />
      </View>
      <View style={{ ...row, paddingHorizontal: 10, height: 63, gap: 5 }}>
        <View
          role="button"
          accessibilityLabel="个人设置"
          onPress={() => show("profile")}
          class={hover}
          style={{ ...row, borderRadius: 12, flex: 1, height: 54, paddingHorizontal: 6, gap: 9 }}
        >
          <View
            class="items-center justify-center"
            style={{ backgroundColor: "#e44d3d", width: 27, height: 27, borderRadius: 14 }}
          >
            <Text style={{ color: "white", fontSize: 10 }}>{data().profile.slice(0, 2).toUpperCase()}</Text>
          </View>
          <View style={{ flex: 1, gap: 2 }}>
            <Text style={{ fontSize: 14, color: ink, numberOfLines: 1 }}>{data().profile}</Text>
            <View style={{ ...row, gap: 5 }}>
              <Text style={{ fontSize: 12, color: gray }}>本地 · ACP</Text>
              <View style={{ width: 5, height: 5, borderRadius: 3, backgroundColor: "#c77c00" }} />
              <Text style={{ fontSize: 11.5, fontWeight: 550, color: "#8a5a00" }}>Bypass</Text>
            </View>
          </View>
        </View>
        <If when={!web}>
          <Btn
            name="连接设置"
            click={() => show("connect")}
            icon="mark"
            size={13}
            color="#24a575"
            width={27}
            height={27}
            style={{ borderWidth: 2, borderColor: gray, marginRight: 3 }}
          />
        </If>
      </View>
    </View>
  );
}
export function Topbar() {
  return (
    <View style={{ height: 46, ...row }}>
      <Btn name="打开侧栏" icon="panel-left" color={gray} click={toggleSide} style={{ marginLeft: 8 }} />
    </View>
  );
}
