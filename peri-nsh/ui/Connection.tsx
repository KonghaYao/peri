import { Text, View, signal } from "nsh";
import { exportText } from "../saved";
import {
  connect,
  web,
  pending,
  launchDesktop,
  origin,
} from "../api";
import {
  unreadable,
  activeThread,
  busy,
  close,
  cwd,
  miniMode,
  model,
  setModel,
  current,
  fail,
  desktopAvailable,
  pairing,
  port,
  ready,
  show,
  tell,
  threads,
} from "../store";
import { ask, answer, answering, reply, confirmRecovery, type Question } from "../turn";
import { browse } from "../actions";
import { Action, Explain, Field, Primary, Rule, Section } from "./form";
import { accent, Btn, gray, ink } from "./controls";
export function Restore() {
  return (
    <View>
      <Explain>输入框里已有草稿。恢复失败消息会替换当前文字、附件和模型选择。</Explain>
      <Primary label="替换当前草稿" on={confirmRecovery} />
      <Action label="保留现有草稿" on={close} />
    </View>
  );
}
export function Connect() {
  const address = signal(port()),
    secret = signal(web ? "" : pairing());
  unreadable.set(null);
  pending.set("");
  return (
    <View>
      <Explain>
        {cwd() ? "当前工作区 · " + cwd() : "连接后，可以继续这个工作区里的会话。"}
      </Explain>
      <If when={!web}>
        <Field label="本机端口" value={address()} set={address.set} />
      </If>
      <Field
        label={web ? "本次配对码" : "桌面配对码"}
        masked
        placeholder={web ? "仅在服务重启后需要填写" : "从启动服务的终端复制"}
        value={secret()}
        set={secret.set}
      />
      <Explain>
        {miniMode() === "managed" ? "由客户端启动 Mini，退出启动器时一起关闭。" :
          miniMode() === "external" ? "已连接外部 Mini。退出客户端不会关闭该服务。" :
          "桌面配对码仅用于连接本机启动器。"}
      </Explain>
      <Primary
        label={busy() ? "正在连接…" : ready() ? "重新连接" : "连接本机 Peri"}
        on={() => void connect(address(), web && !secret().trim() ? pairing() : secret())}
        disabled={busy() || !!activeThread()}
      />
      <Action label="Peri 会话" icon="clock-3" on={() => show("history")} />
      <If when={pending()}>
        <Explain>{pending()}</Explain>
      </If>
      <If when={unreadable() !== null}>
        <Action
          label="导出未读取的记录"
          icon="download"
          on={() =>
            void exportText(unreadable() || "", "json")
              .then(tell)
              .catch(fail)
          }
        />
      </If>
      <Rule />
      <Explain>
        会话在 Mini 的独立目录执行工具。项目目录用于区分工作区，文件需要主动添加。请只在信任的设备上使用。
      </Explain>
    </View>
  );
}

export function Models() {
  const value = signal(model());
  const done = () => {
    if (current() || busy()) return;
    setModel(value());
    close();
  };
  return (
    <View>
      <If when={current()} else={
        <View>
          <Explain>仅用于即将创建的会话。留空使用 Mini 默认模型。可用的模型由服务端配置决定。</Explain>
          <Field label="模型 ID" value={value()} set={value.set} placeholder="Mini 默认模型" submit={done} />
          <Primary label="应用于新会话" on={done} disabled={busy()} />
        </View>
      }>
        <Explain>{"当前模型 · " + (model() || "Mini 默认模型")}</Explain>
        <Explain>要使用其他模型，请先新建会话。</Explain>
      </If>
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
export function Desktop() {
  const err = signal("");
  async function launch() {
    try {
      await launchDesktop();
      close();
      tell("已请求打开 Peri 桌面应用");
    } catch (e) {
      err.set(String(e));
    }
  }
  return (
    <View>
      <If
        when={web}
        else={
          <View>
            <Explain>当前已在 Peri 桌面应用中。</Explain>
            <Action icon="globe" label="打开网页版" on={() => void browse(origin() + "/").catch(fail)} />
          </View>
        }
      >
        <If when={desktopAvailable()} else={
          <View>
            <Explain>本次启动没有指定桌面程序。要在本机打开桌面端，请从客户端目录运行以下命令，再输入终端显示的配对码。</Explain>
            <Text style={{ margin: 10, fontSize: 14, color: ink, userSelect: "text" }}>npm run desktop -- --port 0</Text>
          </View>
        }>
          <Explain>网页和桌面端各自保存草稿，可通过同一个本机服务读取会话。</Explain>
          <Primary label="启动桌面应用" on={() => void launch()} />
        </If>
        <If when={err()}>
          <Explain>{err()}</Explain>

        </If>
      </If>
    </View>
  );
}
