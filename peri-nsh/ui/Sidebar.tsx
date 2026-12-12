import { Scroll, Text, View, signal, windowSize } from "nsh";
import {
  allProjects,
  group,
  collapsed,
  compact,
  current,
  data,
  demo,
  goWork,
  navigate,
  newChat,
  openThread,
  previews,
  recents,
  show,
  toggleSide,
  work,
} from "../store";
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
          fontSize: 15.6,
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
      <Text style={{ flex: 1, color: muted, fontSize: 15.4, fontWeight: 500 }}>{p.title}</Text>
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
        <Btn
          click={() => show("connect")}
          name="Peri 连接"
          style={{ gap: 9, paddingLeft: 5, paddingRight: 7, borderRadius: 9 }}
        >
          <Text style={{ fontSize: 20, fontWeight: 650, color: "#090909", letterSpacing: -0.4 }}>Peri</Text>
          <Icon name="chevron-down" color={muted} size={15} />
        </Btn>
        <View style={{ flex: 1 }} />
        <Btn click={() => show("search")} name="搜索聊天" icon="search" color={muted} size={21} />
        <Btn click={toggleSide} name="收起侧栏" icon="panel-left" color={muted} size={21} />
      </View>
      <Scroll
        style={{ flex: 1 }}
        contentStyle={{ paddingLeft: 5, paddingRight: 18, paddingTop: 14, paddingBottom: 18 }}
      >
        <Item title="新聊天" icon="square-pen" height={40} click={newChat} />
        <Item title="dot" icon="dot" height={40} click={() => show("dot")} />
        <Item title="资料空间" icon="files" height={40} click={() => show("libraries")} />
        <Item title="插件" icon="plugin" height={40} click={() => show("plugins")} />
        <Item title="更多" icon="layout-grid" height={40} click={() => show("more")} />
        <Heading title="最近" />
        <View style={{ height: 3 }} />
        <Each of={recents().slice(0, counts())} key={(t) => t.id}>
          {(t) => <Item title={t().title} selected={current() === t().id} click={() => openThread(t().id)} />}
        </Each>
        <If when={!recents().length}>
          <Item title="开始第一条对话" click={newChat} />
        </If>
        <If when={recents().length > counts()}>
          <Item title="查看更多" click={() => counts.update((n) => n + 20)} />
        </If>
        <Heading title="项目" add />
        <View style={{ height: 3 }} />
        <Each of={allProjects()} key={(p) => p.id}>
          {(p) => {
            const active = () => work() && group() === p().id;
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
                      navigate(p().id, true);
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
            <Text style={{ color: "white", fontSize: 11 }}>{data().profile.slice(0, 2).toUpperCase()}</Text>
          </View>
          <View style={{ flex: 1, gap: 2 }}>
            <Text style={{ fontSize: 15, color: ink, numberOfLines: 1 }}>{data().profile}</Text>
            <Text style={{ fontSize: 13, color: gray }}>{demo() ? "演示模式" : "本地 · ACP"}</Text>
          </View>
        </View>
        <Btn
          name="连接设置"
          click={() => show("connect")}
          icon="mark"
          size={13}
          color={demo() ? "#cecece" : "#24a575"}
          width={27}
          height={27}
          style={{ borderWidth: 2, borderColor: gray, marginRight: 3 }}
        />
      </View>
    </View>
  );
}
export function Topbar() {
  return (
    <View style={{ height: 46, ...row, justifyContent: "center" }}>
      <If when={collapsed() || compact()}>
        <Btn
          name="打开侧栏"
          icon="panel-left"
          color={gray}
          click={toggleSide}
          style={{ position: "absolute", left: 8 }}
        />
      </If>
      <View
        style={{
          ...row,
          width: compact() ? 192 : 248,
          height: 40,
          marginLeft: compact() ? 0 : 13,
          backgroundColor: "#f5f5f5",
          borderRadius: 24,
        }}
      >
        <Each of={["聊天", "工作"]}>
          {(label, index) => {
            const active = () => work() === (index() === 1);
            return (
              <Btn
                name={label()}
                click={() => (index() === 1 ? goWork() : newChat())}
                height={40}
                style={{
                  flex: active() ? 1.15 : 1,
                  ...(active()
                    ? {
                        backgroundColor: "#ffffff",
                        borderColor: "#ececec",
                        borderWidth: 1,
                        boxShadow: "0px 2px 7px #0000000c",
                      }
                    : {}),
                }}
              >
                <Text
                  style={{
                    fontSize: 15.5,
                    marginLeft: compact() || index() === 1 ? 0 : 17,
                    color: active() ? ink : "#505050",
                    fontWeight: active() ? 550 : 400,
                  }}
                >
                  {label()}
                </Text>
              </Btn>
            );
          }}
        </Each>
      </View>
    </View>
  );
}
