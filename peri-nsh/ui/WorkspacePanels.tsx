import { exportText } from "../saved";
import { computed, signal, Text, View } from "nsh";
import { preview } from "../domain";
import {
  busy,
  close,
  data,
  dotSession,
  navigate,
  panel,
  project,
  recents,
  show,
  sourceId,
  thread,
  change,
  flush,
  fail,
  remote,
  cursor,
  threads,
} from "../store";
import { openHistorySession, openThread, refreshSessions } from "../history";
import { discardProject, forgetThread, saveProject, updateThread, shared, copy } from "../actions";
import { guarded, web } from "../api";
import { Empty, ink } from "./controls";
import { Action, Explain, Field, Primary, Rule, Section } from "./form";
export function Search() {
  const query = signal("");
  const take = signal(24);
  const needle = computed(() => query().trim().toLowerCase());
  const match = (s: string) => s.toLowerCase().includes(needle());
  // Search only until the next page is known. Avoid rescanning every transcript to
  // decide whether the header, empty state and next page button should be visible.
  const hits = computed(() => {
    const result = [];
    if (!needle()) return recents().slice(0, take() + 1);
    for (const t of recents()) {
      if (match(t.title) || t.messages.some((m) => match(m.text))) result.push(t);
      if (result.length > take()) break;
    }
    return result;
  });
  const docs = computed(() =>
    data().sources.filter((s) => match(s.title) || (s.kind !== "image" && match(s.body))),
  );
  const groups = computed(() => data().projects.filter((p) => match(p.title)));
  return (
    <View>
      <Field
        label="搜索内容"
        autoFocus
        value={query()}
        set={(s) => {
          query.set(s);
          take.set(24);
        }}
        placeholder="聊天、项目和来源"
      />
      <If when={hits().length}>
        <Section title="聊天" />
        <Each of={hits().slice(0, take())} key={(t) => t.id}>
          {(t) => (
            <Action
              icon="square-pen"
              label={t().title}
              detail={preview(t()).slice(0, 90)}
              on={() => openThread(t().id)}
            />
          )}
        </Each>
        <If when={hits().length > take()}>
          <Action label="显示更多" icon="chevron-down" on={() => take.update((v) => v + 24)} />
        </If>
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
      <If when={!hits().length && !docs().length && !groups().length}>
        <Empty icon="search" title="没有找到匹配项" detail="试试更短的关键词。" />
      </If>
    </View>
  );
}
export function ProjectForm() {
  const isNew = panel() === "project";
  const name = signal(isNew ? "" : (project()?.title ?? ""));
  const rules = signal(isNew ? "" : (project()?.instructions ?? ""));
  const submit = () => saveProject(name(), rules(), isNew);
  return (
    <View>
      <Field label="项目名称" value={name()} set={name.set} placeholder="新项目" autoFocus submit={submit} />
      <Field
        label="项目说明"
        value={rules()}
        set={rules.set}
        placeholder="在这个项目中，Peri 需要遵守哪些要求？"
        multiline
      />
      <Explain>说明会随项目内每条新消息发送。需要的文件和来源可在输入区单独选择。</Explain>
      <Primary label={isNew ? "创建项目" : "保存更改"} on={submit} disabled={!name().trim()} />
    </View>
  );
}
export function ProjectMenu() {
  return (
    <View>
      <Action label="在项目中新建聊天" icon="square-pen" on={() => navigate(data().project)} />
      <Action label="项目设置" icon="settings-2" detail="编辑名称和项目说明" on={() => show("settings")} />
      <Action label="管理项目来源" icon="files" on={() => show("manage")} />
      <Action label="分享项目摘要" icon="upload" on={() => show("share")} />
      <Rule />
      <Action label="移除项目" icon="x" danger on={() => show("delete")} />
    </View>
  );
}
export function Delete() {
  return (
    <View>
      <Explain>
        将移除「{project()?.title}」和项目说明及未发送的项目草稿。聊天和来源会保留为未分组，Peri
        中的会话也会保留。
      </Explain>
      <Primary label="确认移除项目" danger on={discardProject} />
    </View>
  );
}
export function ThreadPanel() {
  const t = thread()!;
  const removing = signal(false);
  return (
    <View>
      <Explain>会话标题和消息保存在 Peri。这里只调整本地归属与归档状态。</Explain>
      <Section title="移动聊天" />
      <Each of={data().projects}>
        {(p) => (
          <Action
            icon="folder"
            label={p().title}
            selected={t.project === p().id}
            on={() => {
              if (updateThread(t, { project: p().id })) openThread(t.id);
            }}
          />
        )}
      </Each>
      <Action
        icon="folder"
        label="设为未归属"
        selected={!t.project}
        on={() => {
          if (updateThread(t, { project: "" })) openThread(t.id);
        }}
      />
      <Rule />
      <Action
        label="归档聊天"
        icon="archive"
        on={() => {
          if (updateThread(t, { archived: true })) navigate(t.project);
        }}
      />
      <If
        when={removing()}
        else={<Action label="移除本地归属" danger icon="x" on={() => removing.set(true)} />}
      >
        <Explain>
          将移除本机的「{t.title}」归属和它的未发送草稿。Peri 中的会话和消息会保留，之后可在
          「未归属」中重新打开。
        </Explain>
        <Primary label="确认移除本地归属" danger on={() => forgetThread(t.id)} />
        <Action label="保留归属" on={() => removing.set(false)} />
      </If>
    </View>
  );
}
export function Archive() {
  const items = () => threads().filter((t) => t.archived);
  return (
    <View>
      <If when={!items().length}>
        <Empty title="暂无已归档的聊天" detail="在聊天右上角菜单中可以归档。" icon="archive" />
      </If>
      <Each of={items()} key={(t) => t.id}>
        {(t) => (
          <Action
            label={t().title}
            detail="恢复并打开"
            icon="rotate-ccw"
            on={() => {
              const item = t();
              if (updateThread(item, { archived: false })) openThread(item.id);
            }}
          />
        )}
      </Each>
    </View>
  );
}
export function Share() {
  const text = shared();
  type ShareHost = { navigator?: { share?: (data: { title: string; text: string }) => Promise<void> } };
  const system = (globalThis as unknown as ShareHost).navigator;
  const shareSystem = async () => {
    try {
      await system?.share?.({ title: thread()?.title || project()?.title || "Peri", text });
    } catch (e) {
      if (!(e instanceof Error && e.name === "AbortError")) fail(e);
    }
  };
  const exportStatus = signal("");
  const download = () =>
    void exportText(text, "md")
      .then(exportStatus.set)
      .catch((e) => exportStatus.set(String(e)));
  return (
    <View>
      <Explain>
        {thread()
          ? "将导出当前会话。历史由 Peri 提供，可能含项目说明、工具输出和附件正文。"
          : "将分享项目名称、未归档聊天的标题和来源名称及链接。"}
        请检查预览，确认不含敏感信息。
      </Explain>
      <View style={{ backgroundColor: "#f5f5f5", margin: 8, padding: 15, borderRadius: 15 }}>
        <Text style={{ fontSize: 13.5, lineHeight: 23, color: ink, userSelect: "text" }}>{text}</Text>
      </View>
      <Primary label="复制 Markdown" on={() => void copy(text).catch(fail)} />
      <If when={typeof system?.share === "function"}>
        <Action label="系统分享" icon="upload" on={() => void shareSystem()} />
      </If>
      <Action label="导出 Markdown" icon="download" on={download} />
      <If when={exportStatus()}>
        <Explain>{exportStatus()}</Explain>
      </If>
    </View>
  );
}
function historyDetail(item: { sessionId: string; title: string; updatedAt?: string }) {
  const d = new Date(item.updatedAt || "");
  const pad = (n: number) => String(n).padStart(2, "0");
  const local = Number.isFinite(d.getTime())
    ? d.getFullYear() +
      "年" +
      (d.getMonth() + 1) +
      "月" +
      d.getDate() +
      "日 " +
      pad(d.getHours()) +
      ":" +
      pad(d.getMinutes())
    : "";
  const id = !item.title?.trim() || item.title === "新聊天" ? item.sessionId : "";
  return [local, id].filter(Boolean).join(" · ");
}
export function History() {
  const sync = () => void guarded(() => refreshSessions());
  const unowned = (id: string) => !data().sessions[id]?.project;
  // dot has its own entry in the sidebar; opening it here must not link it to a project.
  const sessions = () => remote().filter((t) => !dotSession() || t.sessionId !== dotSession());
  const detail = (item: { sessionId: string; title: string; updatedAt?: string }) =>
    [historyDetail(item), unowned(item.sessionId) ? "未归属" : ""].filter(Boolean).join(" · ");
  return (
    <View>
      <Action
        label="刷新 Peri 会话"
        detail="会话列表来自 Peri；打开后按需读取历史，不写入本地。"
        icon="refresh-cw"
        disabled={busy()}
        on={sync}
      />
      <Rule />
      <Each of={sessions()} key={(t) => t.sessionId}>
        {(t) => (
          <Action
            label={t().title?.trim() || "未命名会话"}
            detail={detail(t())}
            icon="square-pen"
            disabled={busy()}
            on={() => openHistorySession(t().sessionId)}
          />
        )}
      </Each>
      <If when={cursor()}>
        <Action
          label="加载下一页"
          icon="chevron-down"
          disabled={busy()}
          on={() => void guarded(() => refreshSessions(true))}
        />
      </If>
      <If when={!busy() && !sessions().length}>
        <Empty icon="folder" title="没有远端会话" detail="从项目中新建聊天开始使用 Peri。" />
      </If>
    </View>
  );
}
export function Profile() {
  const name = signal(data().profile);
  const submit = () => {
    if (name().trim()) {
      change({ profile: name().trim().slice(0, 40) });
      flush();
      close();
    }
  };
  return (
    <View>
      <Field label="本地显示名" value={name()} set={name.set} submit={submit} />
      <Primary label="保存" on={submit} />
      <Rule />
      <If when={!web}>
        <Action label="连接管理" on={() => show("connect")} icon="plug" />
      </If>
      <Action label="归档聊天" on={() => show("archive")} icon="archive" />
      <Action label="本地数据" on={() => show("storage")} icon="files" />
      <Action label="快捷键与帮助" on={() => show("help")} icon="book-open" />
    </View>
  );
}
export function More() {
  return (
    <View>
      <Action label="新建项目" icon="folder-plus" on={() => show("project")} />
      <Action label="搜索聊天" icon="search" on={() => show("search")} />
      <Action label="Peri 会话" icon="clock-3" on={() => show("history")} />
      <Action label="已归档" icon="archive" on={() => show("archive")} />
      <Rule />
      <If when={!web}>
        <Action label="连接管理" icon="plug" on={() => show("connect")} />
      </If>
      <Action label="打开桌面应用" icon="monitor" on={() => show("desktop")} />
      <Action label="快捷键与帮助" icon="book-open" on={() => show("help")} />
    </View>
  );
}
