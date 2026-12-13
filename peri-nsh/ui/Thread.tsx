import {
  List, Scroll, Text, View, signal, computed, effect, cleanup, keymap,
  type ListRef, type InputRef, type ReadonlyListSource,
} from "nsh";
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

// A history refresh replaces the snapshot. During a turn, only append
// operations are allowed, so measuring an addition never needs a linear diff.
function transcript(rows: Message[]): ReadonlyListSource<Message> {
  return {
    length: rows.length,
    at: (i) => rows[i],
    spliceFrom(previous) {
      const n = previous.length;
      if (n && n < rows.length && previous.at(0) === rows[0] && previous.at(n - 1) === rows[n - 1]) {
        return [n, 0, rows.length - n];
      }
    },
  };
}

function Conversation() {
  // Draft edits rebuild the thread metadata but leave the transcript intact.
  const empty: Message[] = [];
  const messages = computed(() => thread()?.messages ?? empty);
  const source = computed(() => transcript(messages()));
  const following = signal(true);
  const isActive = () => !!current() && activeThread() === current();
  let list: ListRef | undefined;
  let head = messages()[0], wasActive = false;

  function bottom() {
    list?.scrollToEnd({ animated: false });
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
    list?.scrollToIndex({ index, viewOffset: 12, animated: false });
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
    if (next !== head) query.set("");
    head = next;
    following.set(true);
    if (starting) bottom();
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
      {/* Reopening cached history must start at the measured end of the new snapshot. */}
      <Each of={[messages()[0]]} key={(head) => head}>
        {() => (
          <List testID="conversation" each={source()} ref={(ref) => { list = ref; }}
            style={{ flex: 1 }} contentStyle={{ paddingTop: 20, paddingBottom: 14, gap: 20 }}
            estimatedItemSize={124} initialScrollAtEnd
            maintainVisibleContentPosition={{ autoscrollToBottomThreshold: 72 }}
            onScroll={(e) => following.set(e.contentSize.height - e.offset.y - e.size.height < 72)}
            footer={() => (
              <If when={isActive()}><View style={maxWidth}><LiveReply /></View></If>
            )}>
            {(item, index) => (
              <View style={{ ...maxWidth, backgroundColor: hits()[hit()] === index() ? "#FFF4CC" : paper, borderRadius: 10 }}>
                <ChatMessage message={item}
                  retry={index() === messages().length - 1 ? () => retry(index()) : undefined} />
              </View>
            )}
          </List>
        )}
      </Each>
      <If when={!following()}>
        <Btn icon="arrow-down" name="回到底部" size={17} color={accent} click={() => {
          following.set(true);
          bottom();
        }} style={{
          position: "absolute", bottom: 8, alignSelf: "center", borderRadius: 18,
          borderWidth: 1, borderColor: line, backgroundColor: paper, boxShadow: "0px 3px 8px #00000010",
        }} />
      </If>
    </View>
  );
}

export function ThreadView() {
  return (
    <View style={{ flex: 1, paddingHorizontal: phone() ? 12 : 22, paddingBottom: phone() ? 14 : 24 }}>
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
