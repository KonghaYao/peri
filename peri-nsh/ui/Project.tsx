import { Scroll, Text, View, signal } from "nsh";
import { dateLabel, preview } from "../domain";
import { adding, chats, phone, project, show, sourceId, sources, tab } from "../store";
import { openThread } from "../history";
import { Btn, BypassBadge, Empty, Icon, gray, hover, ink, line, maxWidth, muted, row } from "./controls";
import { Composer } from "./Composer";
export function Project() {
  return (
    <If
      when={project()}
      else={
        <View style={{ flex: 1, justifyContent: "center" }}>
          <Empty
            icon="folder"
            title="还没有项目"
            detail="新建项目后，聊天和资料都会归到项目中。"
            label="新建项目"
            click={() => show("project")}
          />
        </View>
      }
    >
      <ProjectBody />
    </If>
  );
}
function ProjectBody() {
  const take = signal(36);
  return (
    <Scroll style={{ flex: 1 }} contentStyle={{ paddingHorizontal: phone() ? 14 : 30, paddingBottom: 48 }}>
      <View style={{ ...maxWidth, paddingTop: phone() ? 16 : 27 }}>
        <View
          style={{
            ...row,
            height: 41,
            gap: phone() ? 8 : 12.3,
            marginBottom: phone() ? 16 : 26,
            paddingLeft: 5,
          }}
        >
          <Icon name="folder-closed" size={phone() ? 24 : 31} stroke={1.65} />
          <Text
            style={{
              flex: 1,
              fontSize: phone() ? 21 : 25.5,
              letterSpacing: -0.22,
              fontWeight: 570,
              color: ink,
              numberOfLines: 1,
            }}
          >
            {project()?.title}
          </Text>
          <BypassBadge />
          <Btn
            name="分享"
            icon="upload"
            size={20}
            font={14.5}
            label={phone() ? undefined : "分享"}
            click={() => show("share")}
            height={40}
            style={{
              borderWidth: 1,
              borderColor: "#dfdfdf",
              paddingHorizontal: phone() ? 0 : 12,
              marginLeft: 1,
            }}
          />
          <Btn
            name="项目选项"
            icon="ellipsis"
            size={21}
            click={() => show("options")}
            width={40}
            height={40}
            style={{ borderWidth: 1, borderColor: "#dfdfdf" }}
          />
        </View>
        <Composer home />
        <View style={{ ...row, height: 42, marginTop: 17, gap: 4 }}>
          <Each of={["聊天", "来源"]}>
            {(s, i) => {
              const key = () => (i() === 0 ? "chats" : "sources");
              return (
                <Btn
                  name={"项目" + s()}
                  click={() => tab.set(key())}
                  active={tab() === key()}
                  height={40}
                  width={70}
                >
                  <Text
                    style={{
                      color: tab() === key() ? ink : muted,
                      fontWeight: tab() === key() ? 550 : 400,
                      fontSize: 14.5,
                    }}
                  >
                    {s()}
                  </Text>
                </Btn>
              );
            }}
          </Each>
          <View style={{ flex: 1 }} />
          <If when={tab() === "sources"}>
            <Btn name="添加来源" icon="plus" label="添加来源" click={() => adding(false)} />
          </If>
        </View>
        <View style={{ height: 8 }} />
        <If
          when={tab() === "chats"}
          else={
            <View>
              <Each of={sources()} key={(s) => s.id}>
                {(s) => (
                  <View
                    role="button"
                    accessibilityLabel={s().title}
                    class={hover}
                    style={{
                      ...row,
                      gap: 13,
                      borderBottomWidth: 1,
                      borderColor: line,
                      height: 72,
                      paddingHorizontal: 14,
                      borderRadius: 9,
                    }}
                    onPress={() => {
                      sourceId.set(s().id);
                      show("source");
                    }}
                  >
                    <Icon
                      name={s().kind === "link" ? "globe" : s().kind === "image" ? "image" : "file-text"}
                      color={gray}
                    />
                    <View style={{ flex: 1, gap: 4 }}>
                      <Text style={{ fontSize: 15, fontWeight: 500, color: ink, numberOfLines: 1 }}>
                        {s().title}
                      </Text>
                      <Text style={{ fontSize: 13, color: gray, numberOfLines: 1 }}>
                        {s().kind === "image" ? s().mime : s().body.slice(0, 120)}
                      </Text>
                    </View>
                    <Icon name="chevron-right" color={muted} size={16} />
                  </View>
                )}
              </Each>
              <If when={!sources().length}>
                <Empty
                  title="还没有来源"
                  icon="files"
                  detail="添加文件、链接或文字，在对话里按需引用。"
                  label="添加来源"
                  click={() => adding(false)}
                />
              </If>
            </View>
          }
        >
          <Each of={chats().slice(0, take())} key={(t) => t.id}>
            {(t) => (
              <View
                role="button"
                accessibilityLabel={"打开 " + t().title}
                class={hover}
                onPress={() => openThread(t().id)}
                style={{
                  ...row,
                  borderBottomWidth: 1,
                  borderColor: line,
                  height: 72.1,
                  paddingHorizontal: phone() ? 8 : 13,
                  borderRadius: 9,
                  gap: 15,
                }}
              >
                <View style={{ flex: 1, gap: 2 }}>
                  <Text
                    style={{
                      fontSize: 15,
                      letterSpacing: -0.04,
                      fontWeight: 550,
                      lineHeight: 21,
                      color: "#101010",
                      numberOfLines: 1,
                    }}
                  >
                    {t().title}
                  </Text>
                  <Text
                    style={{
                      fontSize: 14.5,
                      lineHeight: 21,
                      letterSpacing: -0.045,
                      color: "#666666",
                      numberOfLines: 1,
                    }}
                  >
                    {preview(t())}
                  </Text>
                </View>
                <Text style={{ fontSize: phone() ? 12 : 14.5, color: muted }}>{dateLabel(t().updated)}</Text>
              </View>
            )}
          </Each>
          <If when={chats().length > take()}>
            <Btn label="更多聊天" name="更多聊天" click={() => take.update((n) => n + 36)} />
          </If>
          <If when={!chats().length}>
            <Empty
              icon="square-pen"
              title="新项目已就绪"
              detail="发送第一条消息，或先在来源中加入项目资料。"
            />
          </If>
        </If>
      </View>
    </Scroll>
  );
}
