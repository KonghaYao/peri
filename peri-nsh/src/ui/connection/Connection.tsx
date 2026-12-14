import { Text, View, signal } from "nsh";
import { exportText } from "../../storage/export";
import { connect, web, pending, launchDesktop, origin } from "../../client/api";
import { unreadable, activeThread, busy, current, ready } from "../../state/workspace";
import { close, fail, show, tell } from "../../state/shell";
import { cwd, miniMode, desktopAvailable, pairing, port } from "../../state/connection";
import { model, setModel } from "../../state/drafts";
import { browse } from "../../client/system";
import { Action, Explain, Field, Primary, Rule } from "../shared/form";
import { ink } from "../shared/controls";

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
