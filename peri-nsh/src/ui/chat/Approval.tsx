import { Text, View, signal } from "nsh";
import { activeThread } from "../../state/workspace";
import { close } from "../../state/shell";
import { threads } from "../../state/sessions";
import { ask, answer, answering, reply, confirmRecovery, type Question } from "../../chat/turn";
import { Action, Explain, Field, Primary, Section } from "../shared/form";
import { accent, Btn, gray, ink } from "../shared/controls";

export function Restore() {
  return (
    <View>
      <Explain>输入框里已有草稿。恢复失败消息会替换当前文字、附件和模型选择。</Explain>
      <Primary label="替换当前草稿" on={confirmRecovery} />
      <Action label="保留现有草稿" on={close} />
    </View>
  );
}
function Choices(p: { request: Question }) {
  const request = p.request;
  const values = signal<Record<string, string[]>>({});
  const selected = (id: string) => values()[id] ?? [];
  const change = (id: string, v: string[]) => values.update((prev) => ({ ...prev, [id]: v }));
  const extra = signal<Record<string, string | undefined>>({});
  const write = (id: string, v?: string) => extra.update((all) => ({ ...all, [id]: v }));
  function answers(q: Question["questions"][number]) {
    const custom = extra()[q.id]?.trim();
    if (!custom) return selected(q.id);
    return q.multiple ? [...new Set([...selected(q.id), custom])] : [custom];
  }
  const ready = () => request.questions.every((q) => answers(q).some((v) => v.trim()));
  const submit = () => {
    if (!ready()) return;
    const content = Object.fromEntries(request.questions.map((q) => [
      q.id, q.multiple ? answers(q) : answers(q)[0],
    ]));
    void answer("accept", content, request.requestId);
  };
  return (
    <View>
      <Each of={request.questions} key={(q) => q.id}>
        {(q) => (
          <View>
            <Section title={q().title + (q().multiple ? " · 可多选" : "")} />
            <If when={q().description}>
              <Text style={{ color: ink, fontSize: 16, lineHeight: 24, fontWeight: 550, margin: 10 }}>
                {q().description}
              </Text>
            </If>
            <Each of={q().options} key={(o) => o.value}>
              {(o) => {
                const checked = () => selected(q().id).includes(o().value);
                return (
                  <Action label={o().label} detail={o().description} selected={checked()} disabled={answering()}
                    on={() => {
                      const list = selected(q().id);
                      const value = o().value;
                      if (!q().multiple) write(q().id);
                      change(q().id, !q().multiple ? [value] :
                        checked() ? list.filter((v) => v !== value) : [...list, value]);
                    }} />
                );
              }}
            </Each>
            <If when={q().options.length} else={
              <Field label={q().title} value={selected(q().id)[0] || ""} set={(text) => change(q().id, [text])} />
            }>
              <If when={extra()[q().id] !== undefined} else={
                <Btn name={"自行填写 " + q().title} label="自行填写" icon="pencil" size={14} font={13}
                  style={{ alignSelf: "flex-start" }} color={accent} disabled={answering()}
                  click={() => write(q().id, "")} />
              }>
                <Field label={"自定义回答 · " + q().title} autoFocus value={extra()[q().id] ?? ""}
                  set={(text) => {
                    if (!q().multiple && text.trim()) change(q().id, []);
                    write(q().id, text);
                  }} />
              </If>
            </If>
          </View>
        )}
      </Each>
      <Primary label="提交回答" disabled={!ready() || answering()} on={submit} />
      <Action label="跳过问题" disabled={answering()} on={() => void answer("decline", undefined, request.requestId)} />
    </View>
  );
}
export function Approval() {
  const request = ask();
  if (!request) return <View />;
  if (request.type === "question") return <Choices request={request} />;
  const title = () => threads().find((t) => t.id === activeThread())?.title || "Peri";
  return (
    <View>
      <Explain>{"发起会话 · " + title()}</Explain>
      <Text style={{ color: ink, fontSize: 16, fontWeight: 550, margin: 10 }}>{request.title}</Text>
      <If when={request.input != null}>
        <Text style={{ color: gray, fontSize: 13, margin: 10, lineHeight: 21, userSelect: "text" }}>
          {JSON.stringify(request.input, null, 2)}
        </Text>
      </If>
      <Explain>仅在了解操作内容并信任来源时允许。关闭窗口会拒绝这次请求。</Explain>
      <Primary label="拒绝本次请求" disabled={answering()} on={() => void reply(null, request.requestId)} />
      <Action icon="shield-check" label="仅允许本次" disabled={answering()}
        on={() => void reply("approve", request.requestId)} />
    </View>
  );
}
