import { Text, View, signal } from "nsh";
import { exportText } from "../saved";
import {
  connect,
  web,
  prepare,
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
  draft,
  edit,
  fail,
  options,
  pairing,
  port,
  ready,
  show,
  tell,
  threads,
} from "../store";
import { ask, answering, reply, confirmRecovery } from "../turn";
import { browse } from "../actions";
import { Action, Explain, Field, Primary, Rule, Section } from "./form";
import { BypassBadge, gray, ink, row } from "./controls";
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
    secret = signal(pairing());
  unreadable.set(null);
  pending.set("");
  return (
    <View>
      <Explain>
        {cwd() ? "当前工作区 · " + cwd() : "连接后进入 Peri 的真实工作区，可导入已有会话。"}
      </Explain>
      <If when={!web}>
        <Field label="本机端口" value={address()} set={address.set} />
        <Field
          label="桌面配对码"
          masked
          placeholder="从启动服务的终端复制"
          value={secret()}
          set={secret.set}
        />
      </If>
      <View style={{ ...row, gap: 8, marginVertical: 7, flexWrap: "wrap" }}>
        <BypassBadge />
        <Text style={{ fontSize: 12.5, color: gray, flexShrink: 1 }}>
          自动批准工具调用；Peri 未确认 Bypass 时拒绝发送。
        </Text>
      </View>
      <Primary
        label={busy() ? "正在连接…" : ready() ? "重新连接" : "连接本机 Peri"}
        on={() => void connect(address(), secret())}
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
        请在可信项目下运行本机服务。Peri
        能在工作目录执行操作。默认使用 Bypass 自动批准工具调用；连接或重连时必须由 Peri
        明确回执 Bypass，否则客户端拒绝发送。
      </Explain>
      <Text style={{ fontSize: 12, lineHeight: 21, margin: 10, color: gray, userSelect: "text" }}>
        node bridge/server.mjs --cwd /path/to/project
      </Text>
    </View>
  );
}
export function Models() {
  pending.set("");
  void prepare();
  const model = signal(""),
    effort = signal("");
  const done = () => {
    edit({ model: model() || draft().model, effort: effort() || draft().effort });
    close();
  };
  return (
    <View>
      <Explain>选择会在发送时应用。Peri 会把变更写入本机配置，影响后续会话。</Explain>
      <If when={busy()}>
        <Explain>正在读取会话配置…</Explain>
      </If>
      <If when={pending()}>
        <Action label="重试" detail={pending()} icon="refresh-cw" on={() => void prepare()} />
      </If>
      <Section title="模型" />
      <Each of={options().models} key={(m) => m.id}>
        {(m) => (
          <Action
            label={m().name}
            selected={(model() || options().model) === m().id}
            on={() => model.set(m().id)}
          />
        )}
      </Each>
      <If when={!options().models.length && !busy()}>
        <Explain>沿用宿主默认模型。</Explain>
      </If>
      <If when={options().efforts.length}>
        <Section title="思考力度" />
        <Each of={options().efforts} key={(m) => m.id}>
          {(m) => (
            <Action
              label={m().name}
              selected={(effort() || options().effort) === m().id}
              on={() => effort.set(m().id)}
            />
          )}
        </Each>
      </If>
      <Primary label="确定" on={done} disabled={busy() || !!pending()} />
    </View>
  );
}
export function Approval() {
  const id = ask()?.requestId;
  const localize = (name: string) =>
    name === "Allow once" ? "本次允许" : name === "Reject" ? "本次拒绝" : name;
  const title = () => threads().find((t) => t.id === activeThread())?.title || "Peri";
  return (
    <View>
      <Explain>发起会话 · {title()}</Explain>
      <Text style={{ color: ink, fontSize: 16, fontWeight: 550, margin: 10 }}>{ask()?.title}</Text>
      <Text style={{ color: gray, fontSize: 12.5, margin: 10, userSelect: "text" }}>{cwd()}</Text>
      <If when={ask()?.input != null}>
        <Text style={{ color: ink, fontSize: 13, margin: 10, lineHeight: 21, userSelect: "text" }}>
          {JSON.stringify(ask()?.input, null, 2)}
        </Text>
      </If>
      <Explain>只批准你了解并信任的操作。关闭此窗口将拒绝请求。</Explain>
      <Primary label="拒绝本次请求" disabled={answering()} on={() => void reply(null, id)} />
      <Each of={(ask()?.options ?? []).filter((o) => o.kind === "allow_once")}>
        {(v) => (
          <Action
            icon="shield-check"
            label={localize(v().name)}
            detail="仅授权这次操作"
            disabled={answering()}
            on={() => void reply(v().id, id)}
          />
        )}
      </Each>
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
        <Explain>
          在本机打开已配置的 Peri 桌面程序。网页版和桌面端各自保存草稿，可通过同一个本机服务读取 Peri 会话。
        </Explain>
        <Primary label="启动桌面应用" on={() => void launch()} />
        <If when={err()}>
          <Explain>{err()}</Explain>
          <Text style={{ margin: 10, fontSize: 13, userSelect: "text", color: ink }}>
            node bridge/server.mjs --desktop /path/to/Peri
          </Text>
        </If>
      </If>
    </View>
  );
}
