import { List, Scroll, Text, View, cleanup, keymap, type InputRef } from "nsh";
import { Input } from "nsh/base";
import type { Message } from "../../domain";
import { historyWindow } from "./historyWindow";
import { activeThread, current, dotActive, navigate, project } from "../../state/workspace";
import { drawer, panel, phone, show } from "../../state/shell";
import { draft, edit } from "../../state/drafts";
import { thread } from "../../state/sessions";
import { ask, recover, loadHistory } from "../../chat/turn";
import { dotTemplates } from "../../chat/dot";
import { Btn, Chip, Icon, accent, danger, gray, ink, line, maxWidth, muted, paper, row } from "../shared/controls";
import { focusDraft } from "./Composer";
import { ChatMessage, LiveReply } from "./ChatMessage";

let closeSearch: (() => boolean) | undefined;
export const dismissThreadSearch = () => closeSearch?.() ?? false;

const blank: Message = { role: "assistant", text: "" };

function Conversation() {
  const view = historyWindow();
  const { messages, following, searching, query, total, hit, marked, move, pending } = view;
  const isActive = () => !!current() && activeThread() === current();
  let findField: InputRef | undefined;
  function find() {
    if (!current() || panel() || drawer() || ask()) return;
    searching.set(true);
    findField?.focus();
  }
  function dismiss() {
    if (!searching()) return false;
    view.change("");
    searching.set(false);
    focusDraft();
    return true;
  }
  closeSearch = dismiss;
  cleanup(() => { if (closeSearch === dismiss) closeSearch = undefined; });
  keymap.bind("mod+f", find, { when: "always" });
  function retry(index: number) {
    const previous = messages()[index - 1];
    recover(messages()[index].retry ?? {
      text: previous?.role === "user" ? previous.text : "", sources: [],
    });
    if (!panel()) focusDraft();
  }

  return (
    <View style={{ flex: 1 }}>
      <View style={{ ...row, height: phone() ? 46 : 58, gap: 4 }}>
        <If when={project()}>
          <Btn tip name="返回项目" icon="folder" size={21} width={30} color={ink} click={() => navigate(project()!.id)} />
        </If>
        <Text style={{ fontSize: 16, flex: 1, color: ink, fontWeight: 600, numberOfLines: 1 }}>
          {thread()?.title}
        </Text>
        <Btn tip name="查找当前聊天" icon="search" size={19} color={ink} active={searching()}
          click={() => searching() ? dismiss() : find()} />
        <Btn tip name="分享聊天" icon="upload" color={ink}
          size={19} click={() => show("share")} />
        <If when={!dotActive()}>
          <Btn tip name="聊天选项" icon="ellipsis" size={21} color={ink} click={() => show("thread")} />
        </If>
        <If when={dotActive() && !project()}>
          <Btn name="关闭 dot" icon="x" click={() => current.set("")} />
        </If>
      </View>
      <If when={searching()}>
        <View style={{ ...row, ...maxWidth, paddingLeft: 12, gap: 5, borderColor: line, borderWidth: 1, borderRadius: 11, height: 42 }}>
          <Icon name="search" color={muted} size={16} />
          <Input accessibilityLabel="查找聊天内容" placeholder="查找消息和工具输出" value={query()}
            ref={(ref) => { findField = ref; }} autoFocus style={{ flex: 1, fontSize: 14, color: ink, padding: 4 }}
            onChange={(e) => view.change(e.value)}
            onSubmit={() => move(1)} submitBehavior="submit" />
          <Text style={{ color: muted, fontSize: 12 }}>
            {pending() === "search" ? "查找中…" : query().trim() && !view.error() ? total() ? (hit() + 1) + " / " + total() : "无结果" : ""}
          </Text>
          <Btn name="上一个结果" icon="chevron-up" size={16} width={28} disabled={!total()} click={() => move(-1)} />
          <Btn name="下一个结果" icon="chevron-down" size={16} width={28} disabled={!total()} click={() => move(1)} />
          <Btn name="关闭查找" icon="x" size={16} click={dismiss} />
        </View>
      </If>
      <If when={searching() && view.excerpt()}>
        <View style={{ ...maxWidth, paddingTop: 8 }}>
          <Text style={{ width: "88%", color: gray, fontSize: 14, lineHeight: 21, userSelect: "text" }}>
            {"工具预览外的匹配 · " + view.excerpt()}
          </Text>
        </View>
      </If>
      <If when={thread()?.loading}>
        <Text style={{ ...maxWidth, color: gray, fontSize: 14, paddingVertical: 10 }}>正在从 Peri 读取历史…</Text>
      </If>
      <If when={thread()?.error}>
        <View style={{ ...row, ...maxWidth, gap: 10 }}>
          <Text style={{ color: danger, fontSize: 14, flex: 1 }}>{thread()!.error}</Text>
          <Btn name="重试读取历史" label="重试" icon="refresh-cw" click={() => {
            const item = thread();
            if (item) void loadHistory(item.id, true);
          }} />
        </View>
      </If>
      <If when={view.error()}>
        <View style={{ ...row, ...maxWidth, gap: 10 }}>
          <Text style={{ color: danger, fontSize: 14, flex: 1 }}>{view.error()}</Text>
          <Btn name="重试本次读取" label="重试" icon="refresh-cw" click={view.retry} />
        </View>
      </If>
      <List testID="conversation" each={messages()} ref={view.attach}
        style={{ flex: 1 }} contentStyle={{ paddingTop: 20 + view.topSpace(), paddingBottom: 14, gap: 20 }}
        estimatedItemSize={124} initialScrollAtEnd
        maintainVisibleContentPosition={{ autoscrollToBottomThreshold: 72 }}
        onScroll={(e) => view.scroll(e.offset.y, e.size.height, e.contentSize.height)}
        header={() => (
          <If when={view.older()}>
            <View style={{ alignItems: "center" }}>
              <Btn name="加载较早消息" label={pending() === "older" ? "读取中…" : "加载较早消息"}
                icon="chevron-up" disabled={!!pending()} click={() => view.more("older")} />
            </View>
          </If>
        )}
        footer={() => (
          <View>
            <If when={view.newer()}>
              <View style={{ alignItems: "center" }}>
                <Btn name="加载较新消息" label={pending() === "newer" ? "读取中…" : "加载较新消息"}
                  icon="chevron-down" disabled={!!pending()} click={() => view.more("newer")} />
              </View>
            </If>
            <If when={view.live() && isActive()}><View style={maxWidth}><LiveReply /></View></If>
          </View>
        )}>
        {(item, index) => (
          <View ref={view.cell(item)} style={{ ...maxWidth, backgroundColor: marked() === item() ? "#FFF4CC" : paper, borderRadius: 10 }}>
            <ChatMessage message={() => messages().length ? item() : blank}
              retry={view.live() && index() === messages().length - 1 ? () => retry(index()) : undefined} />
          </View>
        )}
      </List>
      <If when={current() && (!following() || !view.live())}>
        <Btn icon="arrow-down" name="回到底部" size={17} color={accent} click={view.bottom} style={{
          position: "absolute", bottom: 8, alignSelf: "center", borderRadius: 18,
          borderWidth: 1, borderColor: line, backgroundColor: paper, boxShadow: "0px 3px 8px #00000010",
        }} />
      </If>
    </View>
  );
}

export function ThreadView() {
  return (
    <View accessibilityElementsHidden={!current()}
      style={{ display: current() ? "flex" : "none", flexDirection: "column", flex: 1, paddingHorizontal: phone() ? 12 : 22 }}>
      {/* One recycler per workspace. Hidden cells receive empty text on exit. */}
      <Conversation />
      <If when={dotActive()}>
        <View style={{ ...maxWidth, paddingTop: 8 }}>
          <View style={{ ...row, gap: 6, paddingBottom: 8 }}>
            <Text style={{ fontSize: 12, color: muted }}>dot 模板</Text>
            <Scroll horizontal scrollbar={false} style={{ flex: 1 }} contentStyle={{ ...row, gap: 6 }}>
              <Each of={dotTemplates} key={(t) => t}>
                {(t) => (
                  <Chip label={t()} click={() => {
                    edit({ text: [draft().text, t()].filter(Boolean).join("\n") });
                    focusDraft();
                  }} />
                )}
              </Each>
            </Scroll>
          </View>
        </View>
      </If>
    </View>
  );
}
