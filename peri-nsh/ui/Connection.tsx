import { Text, View, signal } from "nsh";
import { exportText } from "../saved";
import {
  conflict,
  resolveImport,
  connect,
  web,
  prepare,
  pending,
  launchDesktop,
  origin,
  authorizeFork,
} from "../api";
import {
  unreadable,
  activeThread,
  busy,
  close,
  cwd,
  demo,
  draft,
  edit,
  fail,
  options,
  plugins,
  pairing,
  port,
  show,
  tell,
  toggleEntry,
  data,
} from "../store";
import { ask, answering, reply, confirmRecovery } from "../turn";
import { browse } from "../actions";
import { Action, Explain, Field, Primary, Rule, Section } from "./form";
import { Empty, gray, ink } from "./controls";
export function Sync() {
  const item = conflict();
  return (
    <View>
      <Explain>
        「{item?.local.title}」的本地聊天和 Peri 历史不同。本地有 {item?.local.messages.length} 条，Peri 有{" "}
        {item?.incoming.messages.length} 条。
      </Explain>
      <Explain>选择更新后，现有消息会作为本机副本保留在归档中。输入框中的草稿仍在当前聊天中。</Explain>
      <Primary label="保留并打开本地记录" on={() => resolveImport(false)} />
      <Action label="备份到归档并更新" on={() => resolveImport(true)} />
    </View>
  );
}
export function Fork() {
  return (
    <View>
      <Explain>
        此会话已与当前 Peri 进程断开。为避免旧任务自动恢复，继续将创建包含历史消息的新分支。原会话保留在 Peri
        中。
      </Explain>
      <Primary label="创建分支并继续" on={authorizeFork} />
      <Action label="仅查看历史" on={close} />
    </View>
  );
}
export function Restore() {
  return (
    <View>
      <Explain>输入框里已有草稿。恢复失败消息会替换当前文字、附件、插件和模型选择。</Explain>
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
        {demo()
          ? "示例项目与真实工作区分开保存。连接后，可从「更多」导入 Peri 历史。"
          : "当前工作区 · " + cwd()}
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
      <Primary
        label={busy() ? "正在连接…" : demo() ? "连接本机 Peri" : "重新连接"}
        on={() => void connect(false, address(), secret())}
        disabled={busy() || !!activeThread()}
      />
      <If when={!demo()}>
        <Action label="Peri 会话" icon="clock-3" on={() => show("history")} />
        <Action label="切换到演示模式" icon="unplug" on={() => void connect(true)} />
      </If>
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
        能在工作目录执行操作。客户端会在发送前检查默认审批模式，遇到工具请求时由你决定。
      </Explain>
      <Text style={{ fontSize: 13, lineHeight: 21, margin: 10, color: gray, userSelect: "text" }}>
        node bridge/server.mjs --cwd /path/to/project
      </Text>
    </View>
  );
}
export function Plugins() {
  pending.set("");
  void prepare(true);
  return (
    <View>
      <Explain>
        {demo()
          ? "这些本地示例插件会处理下一条演示消息。"
          : "来自当前 Peri 会话。选择只影响下一条消息，可在发送前移除。"}
      </Explain>
      <If when={busy()}>
        <Explain>正在读取会话插件…</Explain>
      </If>
      <Each of={plugins()} key={(v) => v.id}>
        {(v) => (
          <Action
            icon="plugin"
            label={v().name}
            selected={draft().plugins.includes(v().id)}
            disabled={!v().enabled || busy()}
            detail={v().description || v().id}
            on={() => toggleEntry("plugins", v().id)}
          />
        )}
      </Each>
      <If when={!busy() && !plugins().length && !pending()}>
        <Empty title="没有可用插件" icon="plugin" detail="在 Peri 中启用插件，重启本机服务后再试。" />
      </If>
      <If when={pending()}>
        <Action label="重试" detail={pending()} icon="refresh-cw" on={() => void prepare(true)} />
      </If>
      <If when={!demo()}>
        <Action
          icon="settings-2"
          label="管理已安装插件"
          disabled={busy() || !!pending() || !!activeThread()}
          on={() => show("pluginSettings")}
        />
      </If>
      <Primary label={"完成 · 已选 " + draft().plugins.length + " 个插件"} on={close} />
    </View>
  );
}
export function Models() {
  pending.set("");
  void prepare(false);
  const model = signal(""),
    effort = signal("");
  const done = () => {
    edit({ model: model() || draft().model, effort: effort() || draft().effort });
    close();
  };
  return (
    <View>
      <Explain>
        {demo()
          ? "仅供演示。真实模型由连接的 Peri 提供。"
          : "选择会在发送时应用。Peri 会把变更写入本机配置，影响后续会话。"}
      </Explain>
      <If when={busy()}>
        <Explain>正在读取会话配置…</Explain>
      </If>
      <If when={pending()}>
        <Action label="重试" detail={pending()} icon="refresh-cw" on={() => void prepare(false)} />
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
  const title = () => data().threads.find((t) => t.id === activeThread())?.title || "Peri";
  return (
    <View>
      <Explain>发起会话 · {title()}</Explain>
      <Text style={{ color: ink, fontSize: 17, fontWeight: 550, margin: 10 }}>{ask()?.title}</Text>
      <Text style={{ color: gray, fontSize: 13.5, margin: 10, userSelect: "text" }}>{cwd()}</Text>
      <If when={ask()?.input != null}>
        <Text style={{ color: ink, fontSize: 14, margin: 10, lineHeight: 21, userSelect: "text" }}>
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
          <Text style={{ margin: 10, fontSize: 14, userSelect: "text", color: ink }}>
            node bridge/server.mjs --desktop /path/to/Peri
          </Text>
        </If>
      </If>
    </View>
  );
}
