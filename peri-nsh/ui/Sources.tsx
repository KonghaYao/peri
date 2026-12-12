import { Image, Text, View, signal } from "nsh";
import { uid, type Source } from "../domain";
import {
  addToDraft,
  close,
  data,
  draft,
  panel,
  project,
  show,
  sourceId,
  sources,
  tab,
  work,
  fail,
} from "../store";
import {
  addFiles,
  browse,
  collectSource,
  copy,
  removeSource,
  saveSource,
  selected,
  toggleSource,
} from "../actions";
import { Action, Explain, Field, Primary, Rule } from "./form";
import { Btn, Empty, gray, ink, row } from "./controls";
const kind = signal<Source["kind"]>("note");
const attachNew = signal(true);
const limits =
  "单个文件最多 1 MiB，每次最多 8 个、合计 2 MiB。每条消息最多附带 8 张图片。工作区资料总上限为 3 MiB，图片按编码后的大小计算。";
const location = (id: string) => data().projects.find((p) => p.id === id)?.title || "个人空间";
function startNote(link: boolean, attach: boolean) {
  kind.set(link ? "link" : "note");
  attachNew.set(attach);
  sourceId.set("");
  show("note");
}
export function Add() {
  const attach = addToDraft;
  return (
    <View>
      <Action
        label="上传文件或图片"
        detail="UTF-8 文本、代码、PNG、JPEG、WebP、GIF"
        icon="paperclip"
        on={() => void addFiles(attach()).catch(fail)}
      />
      <Action label="添加链接" icon="globe" on={() => startNote(true, attach())} />
      <Action label="粘贴文字" icon="text-quote" on={() => startNote(false, attach())} />
      <Rule />
      <Action label="从资料空间选择" icon="files" on={() => show(attach() ? "files" : "collect")} />
      <If when={attach()}>
        <Action label="选择插件" icon="plugin" on={() => show("plugins")} />
      </If>
      <Explain>
        {attach() ? "文件保存在本机，选中的内容会随消息一起发送。" : "添加到项目的资料不会自动附到消息中。"}
      </Explain>
      <Explain>{limits}</Explain>
    </View>
  );
}
export function Note() {
  const old = selected(),
    link = kind() === "link";
  const name = signal(old?.title || "");
  const content = signal(old?.body || "");
  const submit = () =>
    saveSource(
      {
        id: old?.id || uid(),
        project: old?.project ?? (work() ? data().project : ""),
        kind: kind(),
        title: name() || (link ? content().trim() : ""),
        body: content().trim(),
      },
      attachNew(),
    );
  return (
    <View>
      <Field
        label="名称"
        autoFocus
        value={name()}
        set={name.set}
        placeholder={link ? "默认使用网址" : "例如，项目验收标准"}
      />
      <Field
        label={link ? "网址" : "正文"}
        placeholder={link ? "https://" : "在这里粘贴文字"}
        multiline={!link}
        value={content()}
        set={content.set}
        submit={submit}
      />
      <If when={link}>
        <Explain>仅引用网址，不自动访问网页。</Explain>
      </If>
      <Primary label="保存来源" on={submit} disabled={!content().trim() || (!link && !name().trim())} />
    </View>
  );
}
export function Files() {
  const all = panel() === "libraries";
  const pick = panel() === "files";
  const collect = panel() === "collect";
  const manage = panel() === "manage";
  const q = signal("");
  const items = () => {
    const list = collect
      ? data().sources.filter((s) => s.project !== data().project)
      : all
        ? data().sources
        : sources();
    const query = q().trim().toLowerCase();
    return list.filter((s) => s.title.toLowerCase().includes(query));
  };
  return (
    <View>
      <If when={collect}>
        <Explain>
          选择一份资料复制到「{project()?.title}」。原件保留，副本可单独编辑，不会附到当前消息中。
        </Explain>
      </If>
      <If when={manage}>
        <Explain>仅管理「{project()?.title}」中的资料。添加资料不会自动附到消息中。</Explain>
      </If>
      <Field label="查找资料" placeholder="按名称搜索" value={q()} set={q.set} />
      <If when={!collect}>
        <View style={{ ...row, marginHorizontal: 3, gap: 5 }}>
          <Btn
            name="上传"
            label="上传"
            icon="paperclip"
            size={16}
            font={14}
            click={() => void addFiles(pick).catch(fail)}
          />
          <Btn
            name="链接"
            label="链接"
            icon="globe"
            size={16}
            font={14}
            click={() => startNote(true, pick)}
          />
          <Btn
            name="文字"
            label="文字"
            icon="text-quote"
            size={16}
            font={14}
            click={() => startNote(false, pick)}
          />
        </View>
        <If when={manage}>
          <Action label="从资料空间选择" icon="files" on={() => show("collect")} />
        </If>
        <If when={all}>
          <Explain>新资料将保存到「{location(data().project)}」。</Explain>
        </If>
        <Explain>{limits}</Explain>
      </If>
      <Rule />
      <Each of={items()} key={(s) => s.id}>
        {(s) => (
          <Action
            label={s().title}
            detail={
              all || collect ? location(s().project) : s().kind === "image" ? "图片" : s().body.slice(0, 90)
            }
            icon={s().kind === "link" ? "globe" : s().kind === "image" ? "image" : "file-text"}
            selected={pick && draft().sources.includes(s().id)}
            on={() => {
              if (collect) collectSource(s());
              else if (pick) toggleSource(s());
              else {
                sourceId.set(s().id);
                show("source");
              }
            }}
          />
        )}
      </Each>
      <If when={!items().length}>
        <Empty
          title="还没有匹配的资料"
          detail={collect ? "这里会列出个人空间和其他项目中的资料。" : "可从本机上传，或新建一条笔记。"}
          icon="files"
        />
      </If>
      <If when={pick}>
        <Primary label={"完成 · 已选 " + draft().sources.length + " 项"} on={close} />
      </If>
    </View>
  );
}
export function SourceView() {
  const s = selected()!;
  const confirm = signal(false);
  const used = () => draft().sources.includes(s.id);
  return (
    <View>
      <Text style={{ color: ink, fontSize: 19, fontWeight: 550, margin: 10 }}>{s.title}</Text>
      <If when={s.project !== data().project}>
        <Explain>
          这份资料来自「{location(s.project)}」，当前消息属于「{location(data().project)}」。
        </Explain>
      </If>
      <If
        when={s.kind === "image"}
        else={
          <Text style={{ margin: 10, color: gray, fontSize: 15, lineHeight: 24, userSelect: "text" }}>
            {s.body.slice(0, 5000) + (s.body.length > 5000 ? "\n… 仅预览前 5000 字" : "")}
          </Text>
        }
      >
        <Image src={"data:" + s.mime + ";base64," + s.body} style={{ height: 200, objectFit: "contain" }} />
      </If>
      <Rule />
      <Action
        icon="paperclip"
        label={used() ? "从消息中取消引用" : "在当前消息中引用"}
        on={() => {
          if (toggleSource(s)) {
            close();
            tab.set("chats");
          }
        }}
      />
      <If when={s.kind === "link"}>
        <Action icon="external-link" label="打开网址" on={() => void browse(s.body).catch(fail)} />
      </If>
      <If when={s.kind !== "image"}>
        <Action icon="copy" label="复制全文" on={() => void copy(s.body).catch(fail)} />
      </If>
      <If when={s.kind === "note" || s.kind === "link"}>
        <Action
          label="编辑来源"
          icon="pencil"
          on={() => {
            kind.set(s.kind);
            attachNew.set(false);
            show("note");
          }}
        />
      </If>
      <If when={confirm()}>
        <Explain>删除后，所有草稿都将取消引用这份资料。已发送的消息不受影响。</Explain>
      </If>
      <Action
        icon="x"
        label={confirm() ? "确认删除这份本地资料" : "删除来源"}
        danger
        on={() => (confirm() ? removeSource(s.id) : confirm.set(true))}
      />
    </View>
  );
}
