import { Text, View, signal } from "nsh";
import { autoConnect, connecting, connectError, web } from "../../client/api";
import { phone, show } from "../../state/shell";
import { unreadable, storageError } from "../../state/workspace";
import { Brand, danger, gray, ink, paper, row } from "../shared/controls";
import { Primary, Action, Field } from "../shared/form";

export function Welcome() {
  const error = () => storageError() || connectError();
  const code = signal("");
  const submit = () => web ? void autoConnect(code()) : show("connect");
  return (
    <View style={{ flex: 1, backgroundColor: paper, justifyContent: "center", alignItems: "center", padding: 24 }}>
      <View style={{ maxWidth: 420, width: "100%", gap: 14 }}>
        <View style={{ ...row, gap: 10, marginLeft: 8, marginBottom: 14 }}>
          <Brand size={32} />
          <Text style={{ color: ink, fontWeight: 650, fontSize: 22 }}>Peri</Text>
        </View>
        <Text style={{ marginHorizontal: 8, fontSize: phone() ? 24 : 28, color: ink, fontWeight: 600 }}>
          {error() ? "暂时无法打开工作区" : connecting() ? "正在连接本机服务…" : "连接你的工作区"}
        </Text>
        <Text style={{ marginHorizontal: 8, fontSize: 16, lineHeight: 26, color: gray }}>
          {web ? "从启动 Peri 的终端复制本次配对码。刷新此标签页可继续使用，重启服务后需要重新配对。" :
            "输入本机启动器显示的配对码，在这台设备上继续你的对话。"}
        </Text>
        <If when={error()}>
          <Text style={{ marginHorizontal: 8, fontSize: 14, lineHeight: 22, color: danger, userSelect: "text" }}>{error()}</Text>
        </If>
        <If when={web && (!connecting() || !!code())}>
          <Field label="本次配对码" masked autoFocus placeholder="从启动服务的终端复制"
            value={code()} set={code.set} submit={submit} />
        </If>
        <Primary label={web && error() ? "重试连接" : "连接 Peri"} disabled={connecting() || (web && !code().trim())}
          on={submit} />
        <If when={storageError() || unreadable() !== null}>
          <Action label="检查本地数据" icon="files" on={() => show("storage")} />
        </If>
      </View>
    </View>
  );
}
