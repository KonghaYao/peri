import { Text, View } from "nsh";
import { autoConnect, connecting, connectError, web } from "../api";
import { phone, show, unreadable, storageError } from "../store";
import { accent, Brand, danger, gray, ink, paper, row } from "./controls";
import { Primary, Action } from "./form";

export function Welcome() {
  const error = () => storageError() || connectError();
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
          {web ? "此窗口通过本机服务连接 Swarm Mini。请保持启动 Peri 的进程运行。" :
            "输入本机启动器显示的配对码，在这台设备上继续你的对话。"}
        </Text>
        <If when={error()}>
          <Text style={{ marginHorizontal: 8, fontSize: 14, lineHeight: 22, color: danger, userSelect: "text" }}>{error()}</Text>
        </If>
        <If when={!web || !!error() || unreadable() !== null} else={
          <View style={{ ...row, gap: 9, margin: 8 }}>
            <View style={{ width: 8, height: 8, borderRadius: 4, backgroundColor: accent }} />
            <Text style={{ fontSize: 14, color: gray }}>正在检查连接和会话记录</Text>
          </View>
        }>
          <Primary label={web ? "重试连接" : "连接 Peri"} disabled={connecting()}
            on={() => web ? void autoConnect() : show("connect")} />
          <If when={storageError() || unreadable() !== null}>
            <Action label="检查本地数据" icon="files" on={() => show("storage")} />
          </If>
        </If>
      </View>
    </View>
  );
}
