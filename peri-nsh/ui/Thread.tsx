import { Scroll, Text, View, signal, type ScrollRef, type InputRef, computed, effect, cleanup, keymap } from "nsh";
import { Input } from "nsh/base";
import type { Message } from "../domain";
import {
  activeThread, current, dotActive, draft, drawer, edit, navigate, panel,
  phone, project, thread, show,
} from "../store";
import { ask, recover } from "../turn";
import { loadHistory } from "../history";
import { dotTemplates } from "../dot";
import { Btn, Chip, Icon, accent, danger, gray, ink, line, maxWidth, muted, paper, row } from "./controls";
import { Composer, focusDraft } from "./Composer";
import { ChatMessage, LiveReply } from "./ChatMessage";

let closeSearch: (() => boolean) | undefined;
export const dismissThreadSearch = () => closeSearch?.() ?? false;

function matches(m: Message, query: string) {
  const contains = (text?: string) => !!text?.toLowerCase().includes(query);
  return contains(m.text) || m.files?.some(contains) ||
    m.plan?.some((step) => contains(step.content)) ||
    m.tools?.some((tool) => contains(tool.name) || contains(tool.title) || contains(tool.output) ||
      tool.todos?.some((step) => contains(step.content)) || tool.changes?.some((file) => contains(file.path)));
}

function Conversation() {
  // Prepending history must not move the first previously visible row. The tail
  // can grow at the same time, so measuring content height deltas isn't enough.
  const messages = () => thread()?.messages ?? [];
  const initialCount = 16, pageSize = 40;
  let depth = initialCount;
  const recentStart = () => Math.max(0, messages().length - depth);
  const first = signal(recentStart());
  const following = signal(true);
  const visible = computed(() => messages().slice(first()).map((item, i) => ({ item, index: i + first() })));
  const isActive = () => !!current() && activeThread() === current();
  const positions = new Map<number, number>();
  let scroll: ScrollRef | undefined;
  let offset = 0;
  let anchor: { index: number; top: number } | undefined;
  let head = messages()[0], wasActive = false;

  function bottom() {
    scroll?.scrollToEnd({ animated: false });
  }
  function earlier() {
    anchor = { index: first(), top: (positions.get(first()) ?? 0) - offset };
    following.set(false);
    depth += pageSize;
    first.update((n) => Math.max(0, n - pageSize));
  }
  function rowLayout(index: number, y: number) {
    positions.set(index, y);
    if (anchor?.index === index) {
      const target = Math.max(0, y - anchor.top);
      anchor = undefined;
      scroll?.scrollTo({ y: target, animated: false });
    }
  }

  const searching = signal(false);
  const query = signal("");
  const hit = signal(0);
  const hits = computed(() => {
    const term = query().trim().toLowerCase();
    if (!term) return [];
    const results: number[] = [];
    messages().forEach((message, i) => { if (matches(message, term)) results.push(i); });
    return results;
  });
  let findField: InputRef | undefined;
  function locate(n: number) {
    const total = hits().length;
    if (!total) return;
    hit.set((n + total) % total);
    const index = hits()[hit()];
    following.set(false);
    anchor = { index, top: 12 };
    if (index < first()) {
      const next = Math.max(0, index - 4);
      depth = messages().length - next;
      first.set(next);
    } else {
      const y = positions.get(index);
      if (y != null) rowLayout(index, y);
    }
  }
  function find() {
    if (panel() || drawer() || ask()) return;
    searching.set(true);
    findField?.focus();
  }
  function dismiss() {
    if (!searching()) return false;
    query.set("");
    searching.set(false);
    focusDraft();
    return true;
  }
  closeSearch = dismiss;
  cleanup(() => { if (closeSearch === dismiss) closeSearch = undefined; });
  keymap.bind("mod+f", find, { when: "always" });
  effect(() => {
    // History replacement and sending a new prompt resume following. The
    // completion of an existing turn leaves a reader who scrolled up alone.
    const next = messages()[0], active = isActive();
    const starting = active && !wasActive;
    wasActive = active;
    if (next === head && !starting) return;
    if (next !== head) {
      depth = initialCount;
      positions.clear();
      query.set("");
    }
    head = next;
    anchor = undefined;
    following.set(true);
    first.set(recentStart());
    bottom();
  });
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
          <Btn name="返回项目" icon="chevron-left" size={18} width={30} color={gray} click={() => navigate(project()!.id)} />
        </If>
        <Text style={{ fontSize: 16, flex: 1, color: ink, fontWeight: 600, numberOfLines: 1 }}>
          {thread()?.title}
        </Text>
        <Btn name="查找当前聊天" icon="search" size={17} color={gray} active={searching()}
          click={() => searching() ? dismiss() : find()} />
        <Btn name="分享聊天" icon="download" label={phone() ? undefined : "导出"} font={13} color={gray}
          size={17} click={() => show("share")} />
        <If when={!dotActive()}>
          <Btn name="聊天选项" icon="ellipsis" size={18} color={gray} click={() => show("thread")} />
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
            onChange={(e) => { query.set(e.value); locate(0); }}
            onSubmit={() => locate(hit() + 1)} submitBehavior="submit" />
          <Text style={{ color: muted, fontSize: 12 }}>
            {query().trim() ? hits().length ? (hit() + 1) + " / " + hits().length : "无结果" : ""}
          </Text>
          <Btn name="上一个结果" icon="chevron-up" size={16} width={28} disabled={!hits().length} click={() => locate(hit() - 1)} />
          <Btn name="下一个结果" icon="chevron-down" size={16} width={28} disabled={!hits().length} click={() => locate(hit() + 1)} />
          <Btn name="关闭查找" icon="x" size={16} click={dismiss} />
        </View>
      </If>
      <Scroll ref={(s) => { scroll = s; }} style={{ flex: 1 }}
        onLayout={() => { if (following()) bottom(); }}
        onScroll={(e) => {
          offset = e.offset.y;
          following.set(e.contentSize.height - offset - e.size.height < 72);
        }}>
        <View style={{ ...maxWidth, gap: 18, paddingTop: 22, paddingBottom: 26 }}
          onLayout={() => { if (following()) bottom(); }}>
          <If when={first() > 0}>
            <Btn name="较早消息" icon="chevron-up" color={gray} font={13}
              label="显示更早的消息" click={earlier} />
          </If>
          <If when={thread()?.loading}>
            <Text style={{ color: gray, fontSize: 13 }}>正在从 Peri 读取历史…</Text>
          </If>
          <If when={thread()?.error}>
            <View style={{ ...row, gap: 10 }}>
              <Text style={{ color: danger, fontSize: 13, flex: 1 }}>{thread()!.error}</Text>
              <Btn name="重试读取历史" label="重试" icon="refresh-cw" click={() => {
                const item = thread();
                if (item) void loadHistory(item.id, true);
              }} />
            </View>
          </If>
          <Each of={visible()} key={(v) => v.index}>
            {(v) => (
              <View style={hits()[hit()] === v().index ? { backgroundColor: "#FFF4CC", borderRadius: 9 } : {}}
                onLayout={(e) => rowLayout(v().index, e.bounds.origin.y)}>
                <ChatMessage message={() => v().item}
                  retry={v().index === messages().length - 1 ? () => retry(v().index) : undefined} />
              </View>
            )}
          </Each>
          <If when={isActive()}><LiveReply /></If>
        </View>
      </Scroll>
      <If when={!following()}>
        <Btn icon="arrow-down" name="回到底部" size={17} color={accent} click={() => {
          following.set(true);
          bottom();
        }} style={{
          position: "absolute", bottom: 8, alignSelf: "center", borderRadius: 18,
          borderWidth: 1, borderColor: line, backgroundColor: paper, boxShadow: "0px 3px 8px #14271A14",
        }} />
      </If>
    </View>
  );
}

export function ThreadView() {
  return (
    <View style={{ flex: 1, paddingHorizontal: phone() ? 12 : 28, paddingBottom: phone() ? 14 : 22 }}>
      <Each of={[current()]} key={(id) => id}>{() => <Conversation />}</Each>
      <View style={{ ...maxWidth, paddingTop: 8 }}>
        <If when={dotActive()}>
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
        </If>
        <Composer />
      </View>
    </View>
  );
}
