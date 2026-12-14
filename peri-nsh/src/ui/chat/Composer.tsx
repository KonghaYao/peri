import { Scroll, Text, View, cleanup, computed, effect, keymap, signal, type InputRef, type ScrollRef } from "nsh";
import { activeThread, busy, current, data, navigate, project } from "../../state/workspace";
import { adding, drawer, fail, panel, phone, show, tell } from "../../state/shell";
import { attached, draft, draftKey, edit, model, queued, sourceGroup, toggleDraftSource } from "../../state/drafts";
import { thread } from "../../state/sessions";
import {
  Btn,
  Icon,
  accent,
  gray,
  hover,
  ink,
  line,
  muted,
  paper,
  rail,
  row,
  tint,
  type Glyph,
} from "../shared/controls";
import {
  ask,
  send,
  stop,
  preparing,
  cancelPreparation,
  enqueue,
  takeBack,
  cancelQueued,
  willAutoSend,
} from "../../chat/turn";
import { RichDraft } from "./RichDraft";

let field: InputRef | undefined;
let dismissMenu: (() => boolean) | undefined;
export const dismissComposerMenu = () => dismissMenu?.() ?? false;
export function focusDraft() {
  field?.focus();
}

type Choice = { id: string; label: string; detail: string; icon: Glyph; run: () => void };

function commands(): Choice[] {
  const choices: Choice[] = [
    { id: "help", label: "/help", detail: "快捷键与帮助", icon: "circle-help", run: () => show("help") },
    { id: "search", label: "/search", detail: "搜索聊天", icon: "search", run: () => show("search") },
    { id: "attach", label: "/attach", detail: "添加附件", icon: "paperclip", run: () => adding(true) },
    { id: "sources", label: "/sources", detail: "选择资料", icon: "files", run: () => show("files") },
    { id: "project", label: "/project", detail: "新建项目", icon: "folder-plus", run: () => show("project") },
  ];
  if (current()) {
    choices.push({ id: "tools", label: "/tools", detail: "查看会话工具", icon: "terminal", run: () => show("tools") });
    choices.push({ id: "export", label: "/export", detail: "导出当前聊天", icon: "download", run: () => show("share") });
    choices.push({ id: "new", label: "/new", detail: "新建会话", icon: "square-pen", run: () => {
      if (project()) navigate(project()!.id);
      else show("project");
    } });
  } else {
    choices.push({ id: "model", label: "/model", detail: "选择模型", icon: "layers", run: () => show("model") });
  }
  return choices;
}

function PendingDraft() {
  const fileCount = () => queued()?.sources.length ?? 0;
  function retrieve() {
    takeBack();
    if (!queued()) focusDraft();
  }
  return (
    <View style={{ ...row, paddingHorizontal: 14, paddingVertical: 10, gap: 6,
      backgroundColor: rail, borderRadius: 16, borderColor: line, borderWidth: 1 }}>
      <View style={{ flex: 1, gap: 3 }}>
        <View style={{ ...row, gap: 6 }}>
          <Icon name="clock-3" size={14} color={accent} />
          <Text style={{ color: ink, fontWeight: 550, fontSize: 13 }}>
            {willAutoSend() ? "本轮完成后发送" : "待发 · 取回后发送"}
          </Text>
          <If when={fileCount()}>
            <Text style={{ color: muted, fontSize: 12 }}>{fileCount() + " 个附件"}</Text>
          </If>
        </View>
        <If when={willAutoSend()}>
          <Text style={{ color: muted, fontSize: 12, lineHeight: 17 }}>
            切换会话或打开面板后，需取回再发送
          </Text>
        </If>
        <If when={queued()?.text}>
          <Text style={{ fontSize: 14, color: gray, numberOfLines: 2, userSelect: "text" }}>
            {queued()?.text}
          </Text>
        </If>
      </View>
      <Btn name="取回待发" icon="undo-2" color={accent} size={15} label="取回" height={30} font={13} click={retrieve} />
      <Btn name="取消待发" icon="x" size={15} color={muted} height={30} width={30} click={cancelQueued} />
    </View>
  );
}

export function Composer(p: { home?: boolean }) {
  const composing = signal(false);
  const focused = signal(false);
  const picked = signal(0);
  const manual = signal(false);
  const dismissed = signal(false);
  const running = () => !!activeThread() && activeThread() === current();
  const elsewhere = () => !!activeThread() && !running();
  // Draft edits can rebuild the thread projection without changing its transcript.
  const transcript = computed(() => thread()?.messages);
  const history = computed(() => {
    const entries: string[] = [];
    const messages = transcript() ?? [];
    for (let i = messages.length - 1; i >= 0 && entries.length < 1000; i--) {
      const m = messages[i];
      if (m.role === "user" && m.text.trim() && entries[entries.length - 1] !== m.text) entries.push(m.text);
    }
    return entries;
  });
  let recalled = -1;
  let editor: InputRef | undefined;
  let list: ScrollRef | undefined;
  let previous = draftKey();
  effect(() => {
    const key = draftKey();
    if (key !== previous) {
      previous = key;
      dismissed.set(true);
      picked.set(0);
      manual.set(false);
      recalled = -1;
    }
  });

  // A leading slash opens commands, a standalone @-token references local
  // sources. Paths, e-mail addresses and ordinary prose remain editable.
  const trigger = computed(() => {
    if (dismissed() || composing() || panel() || drawer() || ask()) return "";
    if (manual()) return "/";
    const text = draft().text;
    if (/^\/[a-zA-Z\u4e00-\u9fff]*$/.test(text)) return text;
    return text.match(/(?:^|\s)(@[^\s@]*)$/)?.[1] ?? "";
  });
  const choices = computed<Choice[]>(() => {
    const token = trigger();
    if (!token) return [];
    const query = token.slice(1).toLowerCase();
    if (token.startsWith("/")) {
      return commands().filter((c) => c.id.startsWith(query) || c.detail.includes(query));
    }
    const files = data().sources.filter((s) => s.project === sourceGroup() &&
      s.title.toLowerCase().includes(query) && !draft().sources.includes(s.id));
    if (!files.length && !query) {
      return [{ id: "add", label: "添加资料", detail: "文件、链接或笔记", icon: "plus", run: () => adding(true) }];
    }
    return files.map((s) => ({
      id: s.id, label: s.title, icon: s.kind === "link" ? "link" : "file-text",
      detail: s.kind === "link" ? "链接" : s.kind === "note" ? "笔记" : "文件",
      run: () => toggleDraftSource(s.id),
    }));
  });
  function dismiss() {
    if (!choices().length && !manual()) return false;
    manual.set(false);
    picked.set(0);
    dismissed.set(true);
    return true;
  }
  dismissMenu = dismiss;
  cleanup(() => {
    if (field === editor) field = undefined;
    if (dismissMenu === dismiss) dismissMenu = undefined;
  });

  function openCommands() {
    if (manual() || (choices().length && trigger().startsWith("/"))) {
      dismiss();
    } else {
      dismissed.set(false);
      picked.set(0);
      manual.set(true);
    }
    focusDraft();
  }
  function select(item: Choice) {
    const remove = manual() ? 0 : trigger().length;
    dismiss();
    if (remove) edit({ text: draft().text.slice(0, -remove) });
    item.run();
    if (!panel()) focusDraft();
  }
  function change(text: string) {
    dismissed.set(false);
    manual.set(false);
    picked.set(0);
    list?.scrollTo({ y: 0, animated: false });
    recalled = -1;
    edit({ text });
  }
  function recall(delta: number) {
    if (choices().length) {
      const length = choices().length;
      picked.update((v) => (v + length + delta) % length);
      list?.scrollTo({ y: Math.max(0, picked() - 2) * 36, animated: false });
      return;
    }
    // Never take the arrows away from an edited draft or multiline selection.
    if ((recalled < 0 && draft().text) || !history().length) return;
    if (recalled >= 0 && draft().text !== history()[recalled]) {
      recalled = -1;
      return;
    }
    recalled = Math.max(-1, Math.min(history().length - 1, recalled - delta));
    if (recalled < 0 && !draft().text) return;
    dismissed.set(true);
    edit({ text: history()[recalled] ?? "" });
    editor?.setSelection(draft().text.length);
  }
  effect(() => {
    if (!focused() || composing() || panel() || drawer() || ask()) return;
    if (!choices().length) {
      if (draft().text && (recalled < 0 || draft().text !== history()[recalled])) return;
      if (!history().length) return;
    }
    const up = keymap.bind("ArrowUp", () => recall(-1), { when: "always", repeat: true });
    const down = keymap.bind("ArrowDown", () => recall(1), { when: "always", repeat: true });
    return () => { up(); down(); };
  });
  const hasInput = () => !!draft().text.trim() || !!attached().length;
  const canQueue = () => running() && !queued() && hasInput() && !choices().length;
  const blocked = () => !!activeThread() || busy() || !hasInput();
  function submit() {
    if (drawer() || panel() || composing() || ask()) return;
    const choice = choices()[picked()];
    if (choice) return select(choice);
    if (running() && hasInput()) {
      return tell(queued() ? "已有待发消息，当前草稿已保留" : "当前回复尚未结束，可点击“加入队列”稍后发送");
    }
    if (elsewhere()) return tell("另一会话仍在运行，草稿已保留");
    if (!blocked()) void send().catch(fail);
  }
  keymap.bind("mod+enter", submit, { when: "always" });
  return (
    <View style={{ width: "100%", gap: 8 }}>
      <If when={queued()}><PendingDraft /></If>
      <If when={choices().length}>
        <View style={{ borderRadius: 18, borderWidth: 1, borderColor: line, backgroundColor: paper, padding: 8,
          boxShadow: "0px 4px 16px #0000000D", gap: 4 }}>
          <View style={{ ...row, paddingHorizontal: 8 }}>
            <Text style={{ color: muted, fontSize: 12, flex: 1 }}>{trigger().startsWith("@") ? "引用资料" : "会话命令"}</Text>
            <If when={!phone()}><Text style={{ color: muted, fontSize: 12 }}>↑ ↓ 选择　Enter 确认　Esc 关闭</Text></If>
            <Btn name="关闭建议" icon="x" click={dismiss} size={14} color={muted} height={26} width={26} />
          </View>
          <Scroll style={{ maxHeight: 180 }} ref={(ref) => { list = ref; }}>
            <Each of={choices()} key={(item) => item.id}>
              {(c, i) => (
                <View role="button" accessibilityLabel={c().label} onPress={() => select(c())} class={hover}
                  style={{ ...row, gap: 10, height: 36, borderRadius: 7, paddingHorizontal: 9,
                    ...(picked() === i() ? { backgroundColor: tint } : {}) }}>
                  <Icon name={c().icon} size={16} color={picked() === i() ? accent : gray} />
                  <Text style={{ fontSize: 14, color: ink, flex: 1, numberOfLines: 1 }}>{c().label}</Text>
                  <Text style={{ fontSize: 13, color: gray }}>{c().detail}</Text>
                </View>
              )}
            </Each>
          </Scroll>
        </View>
      </If>
      <View style={{
        borderRadius: 26, backgroundColor: paper, borderWidth: 1, borderColor: focused() ? "#B8B8B8" : line,
        boxShadow: "0px 4px 20px #0000000A, 0px 1px 4px #00000007",
        paddingTop: phone() ? 14 : 17, paddingBottom: 9, paddingHorizontal: 9, gap: 8,
      }}>
        <If when={attached().length}>
          <Scroll horizontal scrollbar={false} style={{ height: 32 }}
            contentStyle={{ ...row, gap: 7, paddingHorizontal: 6 }}>
            <Each of={attached()} key={(s) => s.id}>
              {(s) => (
                <View class={hover} role="button" accessibilityLabel={s().title}
                  onPress={() => toggleDraftSource(s().id)}
                  style={{ ...row, gap: 7, borderRadius: 15, backgroundColor: tint, height: 31, paddingHorizontal: 11 }}>
                  <Icon name={s().kind === "link" ? "link" : "file-text"} color={accent} size={15} />
                  <Text style={{ color: ink, maxWidth: 170, fontSize: 13, numberOfLines: 1 }}>{s().title}</Text>
                  <Icon name="x" color={muted} size={13} />
                </View>
              )}
            </Each>
          </Scroll>
        </If>
        <RichDraft home={p.home} register={(r) => { editor = r; field = r; }}
          focus={(v) => focused.set(v)} composing={(v) => composing.set(v)}
          change={change} submit={submit} />
        <View style={{ ...row, height: 40 }}>
          <Btn name="添加附件" icon="plus" color={ink} size={25} width={40} height={40}
            style={{ borderRadius: 20 }} click={() => adding(true)} />
          <Btn name="文件" icon="at-sign" color={gray} size={18} height={40}
            style={{ borderRadius: 18 }} click={() => show("files")} />
          <Btn name="会话命令" icon="slash" color={gray} size={15} height={40} style={{ borderRadius: 18 }}
            active={trigger().startsWith("/") && !!choices().length} click={openCommands} />
          <View style={{ flex: 1 }} />
          <If when={!canQueue() || !phone()}>
            <If when={preparing() || elsewhere()} else={
              <Btn name={current() ? "会话模型" : "选择模型"} height={40} click={() => show("model")}
                style={{ flexShrink: 1, gap: 5, paddingHorizontal: 9, borderRadius: 20, marginRight: 5 }}>
                <If when={!phone()}><Icon name="bolt" color={ink} size={16} /></If>
                <Text style={{ color: ink, fontSize: phone() ? 14 : 15, fontWeight: 500, flexShrink: 1, numberOfLines: 1 }}>
                  {model() || "默认模型"}
                </Text>
                <If when={!current()}><Icon name="chevron-down" color={muted} size={14} /></If>
              </Btn>
            }>
              <Text style={{ fontSize: 12, flexShrink: 1, numberOfLines: 1, color: gray, marginRight: 6 }}>
                {preparing() ? "正在准备会话…" : "其他会话正在运行"}
              </Text>
            </If>
          </If>
          <If when={canQueue()}>
            <Btn name="加入队列" label="加入队列" icon="clock-3" size={15} color={accent} font={13}
              height={36} style={{ borderRadius: 18, backgroundColor: tint, marginRight: 6 }} disabled={composing()}
              click={() => { if (!composing() && canQueue()) enqueue(); }} />
          </If>
          <Btn name={preparing() ? "取消发送" : running() ? "停止生成" : "发送"}
            icon={running() || preparing() ? "square" : "arrow-up"} color={paper} width={40} height={40}
            size={running() || preparing() ? 15 : 24} stroke={1.8}
            disabled={!running() && !preparing() && blocked() && !choices().length}
            style={{ backgroundColor: accent, borderRadius: 20 }}
            click={() => preparing() ? cancelPreparation() : running() ? stop() : submit()} />
        </View>
      </View>
    </View>
  );
}
