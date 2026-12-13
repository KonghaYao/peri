import { Scroll, Text, View, signal, type ScrollRef, computed, effect } from "nsh";
import { TextView } from "nsh/base";
import {
  activeThread,
  current,
  dotActive,
  draft,
  edit,
  fail,
  liveTools,
  navigate,
  phone,
  project,
  show,
  status,
  streaming,
  thread,
} from "../store";
import { recover } from "../turn";
import { loadHistory } from "../history";
import { dotTemplates } from "../dot";
import { browse, copy } from "../actions";
import { Btn, BypassBadge, Chip, Icon, gray, ink, maxWidth, muted, row } from "./controls";
import { Composer, focusDraft } from "./Composer";
import { ToolCard } from "./ToolCard";
function rich(text: string) {
  return /[`*_[\]#>|$~]|^(?:- |\d+[.)] )|https?:\/\//m.test(text);
}
function Conversation() {
  // Keep a fixed start index while replies append. A moving slice of the last
  // N entries would discard the first row under a reader scrolling upwards.
  const messages = () => thread()?.messages;
  const initialCount = 16,
    pageSize = 40;
  let depth = initialCount;
  const recentStart = () => Math.max(0, (messages()?.length ?? 0) - depth);
  const first = signal(recentStart());
  const following = signal(true);
  const visible = computed(() => messages()?.slice(first()) ?? []);
  const isActive = () => activeThread() === current();
  let scroll: ScrollRef | undefined;
  let offset = 0,
    firstY = 0;
  let anchor: { index: number; top: number } | undefined;
  let head = messages()?.[0],
    wasActive = false;
  function bottom() {
    scroll?.scrollToEnd({ animated: false });
  }
  function earlier() {
    anchor = { index: first(), top: firstY - offset };
    following.set(false);
    depth += pageSize;
    first.update((n) => Math.max(0, n - pageSize));
  }
  function rowLayout(i: number, y: number) {
    if (i === 0) firstY = y;
    // Use the first previously visible row as the anchor. Streaming can
    // change the tail at the same time, and the final page removes the button.
    if (anchor && first() + i === anchor.index) {
      const target = y - anchor.top;
      anchor = undefined;
      scroll?.scrollTo({ y: target, animated: false });
    }
  }
  effect(() => {
    // An accepted history import can replace all messages under the same id.
    const next = messages()?.[0],
      active = isActive();
    // Sending a new prompt resumes following. Receiving the reply leaves
    // a reader who has scrolled up at their chosen position.
    const starting = active && !wasActive;
    wasActive = active;
    if (next === head && !starting) return;
    if (next !== head) depth = initialCount;
    head = next;
    anchor = undefined;
    following.set(true);
    first.set(recentStart());
    bottom();
  });
  return (
    <View style={{ flex: 1 }}>
      <View style={{ ...maxWidth, ...row, height: 52, gap: 6 }}>
        <If when={project()}>
          <Btn name="返回项目" icon="chevron-left" click={() => navigate(project()!.id)} />
        </If>
        <Text style={{ fontSize: 17, flex: 1, color: ink, fontWeight: 550, numberOfLines: 1 }}>
          {thread()?.title}
        </Text>
        <BypassBadge />
        <Btn name="分享聊天" icon="upload" size={19} click={() => show("share")} />
        <If when={!dotActive()}>
          <Btn name="聊天选项" icon="ellipsis" click={() => show("thread")} />
        </If>
        <If when={dotActive() && !project()}>
          <Btn name="关闭 dot" icon="x" click={() => current.set("")} />
        </If>
      </View>
      <Scroll
        ref={(s) => {
          scroll = s;
        }}
        style={{ flex: 1 }}
        onLayout={() => {
          if (following()) bottom();
        }}
        onScroll={(e) => {
          offset = e.offset.y;
          following.set(e.contentSize.height - offset - e.size.height < 72);
        }}
      >
        <View
          style={{ ...maxWidth, gap: 22, paddingTop: 24, paddingBottom: 30 }}
          onLayout={() => {
            if (following()) bottom();
          }}
        >
          <If when={first() > 0}>
            <Btn name="较早消息" label="显示更早的消息" click={earlier} />
          </If>
          <If when={thread()?.loading}>
            <Text style={{ color: gray, fontSize: 13 }}>正在从 Peri 读取历史…</Text>
          </If>
          <If when={thread()?.error}>
            <View style={{ ...row, gap: 10 }}>
              <Text style={{ color: "#ad4325", fontSize: 13, flex: 1 }}>{thread()!.error}</Text>
              <Btn
                name="重试读取历史"
                label="重试"
                icon="refresh-cw"
                click={() => {
                  const item = thread();
                  if (item) void loadHistory(item.id, true);
                }}
              />
            </View>
          </If>
          <Each of={visible()}>
            {(m, i) => (
              <View style={{ gap: 6 }} onLayout={(e) => rowLayout(i(), e.bounds.origin.y)}>
                <If
                  when={m().role === "user"}
                  else={
                    <View style={{ gap: 8 }}>
                      <View style={{ ...row, gap: 6 }}>
                        <Icon name="dot" size={20} />
                        <Text style={{ color: ink, fontSize: 14, fontWeight: 600 }}>Peri</Text>
                      </View>
                      <If when={m().tools?.length}>
                        <View style={{ gap: 6 }}>
                          <Each of={m().tools ?? []} key={(t) => t.id}>
                            {(t) => <ToolCard tool={t} />}
                          </Each>
                        </View>
                      </If>
                      <If when={m().text}>
                        <If
                          when={!m().failed}
                        else={
                          <Text
                            style={{ color: "#ad4325", fontSize: 15, lineHeight: 25, userSelect: "text" }}
                          >
                            {m().text}
                          </Text>
                        }
                      >
                        <If
                          when={rich(m().text)}
                          else={
                            <Text style={{ fontSize: 15.5, lineHeight: 27, userSelect: "text", color: ink }}>
                              {m().text}
                            </Text>
                          }
                        >
                          <TextView
                            markdown={m().text}
                            selectable
                            links="report"
                            onLinkPress={(e) => void browse(e.url).catch(fail)}
                            classes={{ root: "text-[#181818] text-[15px]", paragraph: "text-[15px] leading-7" }}
                            renderImage={() => <Text style={{ color: gray, fontSize: 13 }}>远程图片已隐藏</Text>}
                          />
                        </If>
                      </If>
                      </If>
                      <View style={row}>
                        <If when={m().text}>
                          <Btn
                            name="复制回复"
                            icon="copy"
                            color={gray}
                            size={16}
                            height={30}
                            width={30}
                            click={() => void copy(m().text).catch(fail)}
                          />
                        </If>
                        <If when={m().failed && i() === visible().length - 1}>
                          <Btn
                            name="恢复输入"
                            icon="rotate-ccw"
                            size={15}
                            label="恢复输入"
                            font={13}
                            color={gray}
                            click={() =>
                              recover(
                                m().retry ?? {
                                  text: visible()[i() - 1]?.text || "",
                                  sources: [],
                                  plugins: [],
                                },
                              )
                            }
                          />
                        </If>
                      </View>
                    </View>
                  }
                >
                  <View
                    style={{
                      alignSelf: "flex-end",
                      backgroundColor: "#efefef",
                      paddingVertical: 12,
                      paddingHorizontal: 17,
                      borderRadius: 21,
                      maxWidth: "86%",
                      gap: 2,
                    }}
                  >
                    <Each of={m().files ?? []}>
                      {(file) => <Text style={{ fontSize: 13, color: gray }}>附件 · {file()}</Text>}
                    </Each>
                    <Text style={{ fontSize: 15.5, lineHeight: 26, color: ink, userSelect: "text" }}>
                      {m().text}
                    </Text>
                  </View>
                </If>
              </View>
            )}
          </Each>
          <If when={isActive()}>
            <View style={{ gap: 8 }}>
              <If when={liveTools().length}>
                <Each of={liveTools()} key={(t) => t.id}>
                  {(t) => <ToolCard tool={t} />}
                </Each>
              </If>
              <If when={status()}>
                <Text style={{ fontSize: 13, color: gray, numberOfLines: 2 }}>{status()}</Text>
              </If>
              <If when={streaming()}>
                <Text style={{ fontSize: 15, lineHeight: 26, color: ink }}>{streaming() + " ▍"}</Text>
              </If>
            </View>
          </If>
        </View>
      </Scroll>
      <If when={!following()}>
        <Btn
          icon="arrow-down"
          name="回到底部"
          click={() => {
            following.set(true);
            bottom();
          }}
          style={{
            position: "absolute",
            bottom: 10,
            alignSelf: "center",
            borderWidth: 1,
            borderColor: "#e0e0e0",
            backgroundColor: "white",
          }}
        />
      </If>
    </View>
  );
}
export function ThreadView() {
  return (
    <View style={{ flex: 1, paddingHorizontal: phone() ? 12 : 30, paddingBottom: phone() ? 14 : 22 }}>
      <Conversation />
      <View style={{ ...maxWidth, paddingTop: 8 }}>
        <If when={dotActive()}>
          <View style={{ ...row, gap: 6, paddingBottom: 8 }}>
            <Text style={{ fontSize: 12, color: muted }}>dot 模板</Text>
            <Scroll horizontal scrollbar={false} style={{ flex: 1 }} contentStyle={{ ...row, gap: 6 }}>
              <Each of={dotTemplates} key={(t) => t}>
                {(t) => (
                  <Chip
                    label={t()}
                    click={() => {
                      edit({ text: [draft().text, t()].filter(Boolean).join("\n") });
                      focusDraft();
                    }}
                  />
                )}
              </Each>
            </Scroll>
          </View>
        </If>
        <Composer />
        <Text style={{ fontSize: 11.5, color: muted, textAlign: "center", marginTop: 10 }}>
          Peri · 本机工作区
        </Text>
      </View>
    </View>
  );
}
