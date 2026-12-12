import { Text, View, signal } from "nsh";
import { close, data, flush, ready, storageError, switchWorkspace } from "../store";
import { exportText, originalSample } from "../saved";
import { Action, Explain, Primary, Rule } from "./form";
import { ink } from "./controls";

export function LocalData() {
  const status = signal("");
  const bytes = ready() ? new TextEncoder().encode(JSON.stringify(data())).length : 0;
  const label = () => (ready() ? "备份当前工作区" : "导出未读取的记录");
  const save = async () => {
    try {
      const text = ready() ? JSON.stringify(data()) : await originalSample();
      status.set(await exportText(text, "json"));
    } catch (e) {
      status.set(String(e));
    }
  };
  async function retry() {
    try {
      if (!ready()) await switchWorkspace(true);
      else if (!(await flush())) return;
      close();
    } catch (e) {
      status.set(String(e));
    }
  }
  return (
    <View>
      <If when={storageError()}>
        <Explain>{storageError()}</Explain>
      </If>
      <If when={ready()}>
        <Text style={{ fontSize: 16, color: ink, margin: 10 }}>
          {data().threads.length} 条聊天 · {data().sources.length} 份资料 · {(bytes / 1048576).toFixed(2)} MiB
        </Text>
        <Explain>
          全部工作区合用 NSH 本地存储，额度约 5
          MB。聊天和附件以明文留在此设备。可先备份，再从聊天选项移除本地记录。
        </Explain>
      </If>
      <Explain>备份包含聊天、项目说明、草稿和附件正文，不含本机配对码。请妥善保管。</Explain>
      <Primary label={label()} on={() => void save()} />
      <If when={status()}>
        <Text style={{ fontSize: 14, margin: 10, color: ink, userSelect: "text" }}>{status()}</Text>
      </If>
      <If when={storageError()}>
        <Rule />
        <Action label="重试存储" icon="refresh-cw" on={() => void retry()} />
      </If>
    </View>
  );
}
