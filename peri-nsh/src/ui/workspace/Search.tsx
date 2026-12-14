import { cleanup, computed, signal, View } from "nsh";
import { preview } from "../../domain";
import { data, epoch, histories, navigate } from "../../state/workspace";
import { show, sourceId } from "../../state/shell";
import { recents, threads } from "../../state/sessions";
import { openThread } from "../../chat/navigation";
import { searchBodies, type SearchFailure } from "../../chat/transcript";
import { Empty } from "../shared/controls";
import { Action, Explain, Field, Section } from "../shared/form";

export function Search() {
  const query = signal("");
  const take = signal(24);
  const needle = computed(() => query().trim().toLowerCase());
  const match = (s: string) => s.toLowerCase().includes(needle());
  const bodies = signal(new Set<string>());
  const pending = signal(false);
  const failed = signal<SearchFailure[]>([]);
  function failureDetail() {
    const first = failed()[0];
    if (!first) return "";
    const title = threads().find(t => t.id === first.sessionId)?.title || first.sessionId;
    const reason = first.error instanceof Error ? first.error.message : String(first.error);
    return failed().length + " 个聊天未能搜索 · " + title + " · " + reason;
  }
  const more = signal(false);
  const batchSize = 12;
  let queued: string[] = [];
  const unopened = signal<string[]>([]);
  let timer: ReturnType<typeof setTimeout> | undefined;
  let controller: AbortController | undefined;
  function cancel() {
    clearTimeout(timer);
    controller?.abort();
  }
  cleanup(cancel);
  async function scan(retry = false) {
    const generation = epoch();
    const ids = retry ? failed().slice(0, batchSize).map(f => f.sessionId) : queued.splice(0, batchSize);
    controller = new AbortController();
    const { signal } = controller;
    pending.set(true);
    const errors = await searchBodies(ids, query().trim(), signal, (id) => {
      if (generation === epoch()) bodies.update((old) => new Set(old).add(id));
    });
    if (signal.aborted || generation !== epoch()) return;
    failed.set([...(retry ? failed().slice(batchSize) : failed()), ...errors]);
    more.set(queued.length > 0);
    pending.set(false);
  }
  function changeQuery(value: string) {
    cancel();
    query.set(value);
    take.set(24);
    bodies.set(new Set());
    failed.set([]);
    more.set(false);
    // Snapshot IDs only. Streaming updates must not restart a search or retain
    // an old page of messages. Title, project and source hits remain immediate.
    const visited = histories();
    const candidates = needle() && value.trim().length <= 4096
      ? recents().filter(t => !match(t.title)).map(t => t.id)
      : [];
    queued = candidates.filter(id => Object.hasOwn(visited, id));
    unopened.set(candidates.filter(id => !Object.hasOwn(visited, id)));
    pending.set(queued.length > 0);
    if (queued.length) timer = setTimeout(() => void scan(), 250);
  }
  const hits = computed(() => {
    const result = [];
    if (!needle()) return recents().slice(0, take() + 1);
    for (const t of recents()) {
      if (match(t.title) || bodies().has(t.id)) result.push(t);
      if (result.length > take()) break;
    }
    return result;
  });
  const docs = computed(() =>
    data().sources.filter((s) => match(s.title) || match(s.body)),
  );
  const groups = computed(() => data().projects.filter((p) => match(p.title)));
  return (
    <View>
      <Field
        label="搜索内容"
        autoFocus
        value={query()}
        set={changeQuery}
        placeholder="聊天标题、本次打开过的聊天正文、项目和来源"
      />
      <If when={hits().length}>
        <Section title="聊天" />
        <Each of={hits().slice(0, take())} key={(t) => t.id}>
          {(t) => (
            <Action
              icon="square-pen"
              label={t().title}
              detail={bodies().has(t().id) ? "聊天正文中有匹配" : preview(t()).slice(0, 90)}
              on={() => openThread(t().id, bodies().has(t().id) ? query().trim() : undefined)}
            />
          )}
        </Each>
        <If when={hits().length > take()}>
          <Action label="显示更多" icon="chevron-down" on={() => take.update((v) => v + 24)} />
        </If>
      </If>
      <If when={pending()}>
        <Explain>正在搜索聊天正文…</Explain>
      </If>
      <If when={query().trim().length > 4096}>
        <Explain>关键词过长。搜索聊天正文时请缩短到 4096 个字符以内。</Explain>
      </If>
      <If when={!pending() && failed().length}>
        <Action label="重试搜索" detail={failureDetail()} icon="search" on={() => void scan(true)} />
      </If>
      <If when={!pending() && more()}>
        <Action label="继续搜索聊天正文" icon="chevron-down" on={() => void scan()} />
      </If>
      <If when={!pending() && !more() && unopened().length}>
        <Action label="搜索未打开的聊天正文" icon="search" on={() => {
          queued = unopened();
          unopened.set([]);
          void scan();
        }} />
      </If>
      <If when={groups().length}>
        <Section title="项目" />
        <Each of={groups()} key={(p) => p.id}>
          {(p) => <Action icon="folder" label={p().title} on={() => navigate(p().id)} />}
        </Each>
      </If>
      <If when={docs().length}>
        <Section title="来源" />
        <Each of={docs()} key={(s) => s.id}>
          {(s) => (
            <Action
              icon="file-text"
              label={s().title}
              on={() => {
                sourceId.set(s().id);
                show("source");
              }}
            />
          )}
        </Each>
      </If>
      <If when={!pending() && !failed().length && !more() && !hits().length && !docs().length && !groups().length}>
        <Empty icon="search" title="没有找到匹配项" detail="试试更短的关键词。" />
      </If>
    </View>
  );
}
