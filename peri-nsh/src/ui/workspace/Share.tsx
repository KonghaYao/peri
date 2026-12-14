import { exportText } from "../../storage/export";
import { cleanup, signal, Text, View } from "nsh";
import { epoch, project } from "../../state/workspace";
import { fail } from "../../state/shell";
import { thread } from "../../state/sessions";
import { shared } from "../../chat/transcript";
import { copy } from "../../client/system";
import { Btn, ink, rail, row } from "../shared/controls";
import { Action, Explain, Primary } from "../shared/form";

// Bound layout work in the dialog. Copy, download and system sharing always
// receive the entire snapshot, including the parts outside the current page.
function SharePreview(p: { text: string }) {
  const size = 2400;
  const pages = Math.ceil(p.text.length / size);
  const page = signal(0);
  const boundary = (n: number) => {
    const i = n * size;
    const code = p.text.charCodeAt(i);
    return code >= 0xdc00 && code <= 0xdfff ? i + 1 : i;
  };
  return (
    <View style={{ backgroundColor: rail, margin: 8, padding: 15, borderRadius: 15, gap: 8 }}>
      <If when={pages > 1}>
        <View style={{ ...row, gap: 6 }}>
          <Text style={{ flex: 1, color: ink, fontSize: 13 }}>{"预览 " + (page() + 1) + " / " + pages + " · 导出全文"}</Text>
          <Btn name="上一页预览" icon="chevron-left" disabled={!page()} click={() => page.update((n) => n - 1)} />
          <Btn name="下一页预览" icon="chevron-right" disabled={page() + 1 >= pages} click={() => page.update((n) => n + 1)} />
        </View>
      </If>
      <Text style={{ fontSize: 13.5, lineHeight: 23, color: ink, userSelect: "text" }}>
        {p.text.slice(boundary(page()), boundary(page() + 1))}
      </Text>
    </View>
  );
}

export function Share() {
  const text = signal("");
  const error = signal("");
  const controller = new AbortController();
  cleanup(() => controller.abort());
  async function prepare() {
    const generation = epoch();
    const id = thread()?.id;
    const active = () => !controller.signal.aborted && generation === epoch() && id === thread()?.id;
    error.set("");
    try {
      const contents = await shared(controller.signal);
      if (active()) text.set(contents);
    } catch (e) {
      if (active()) error.set(e instanceof Error ? e.message : String(e));
    }
  }
  void prepare();
  return (
    <View>
      <If when={!text() && !error()}>
        <Explain>正在准备完整会话…</Explain>
      </If>
      <If when={error()}>
        <Explain>{error()}</Explain>
        <Action label="重试导出" icon="download" on={() => void prepare()} />
      </If>
      <If when={text()}>
        <ShareContent text={text()} />
      </If>
    </View>
  );
}
function ShareContent(p: { text: string }) {
  const text = p.text;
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
      <SharePreview text={text} />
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
