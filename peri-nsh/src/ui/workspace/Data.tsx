import { Text, View, signal } from "nsh";
import { close, show } from "../../state/shell";
import { data, flush, ready, storageError, unreadable } from "../../state/workspace";
import { exportText } from "../../storage/export";
import { autoConnect, web } from "../../client/api";
import { Action, Explain, Primary, Rule } from "../shared/form";
import { ink } from "../shared/controls";

export function LocalData() {
  const status = signal("");
  const bytes = ready() ? new TextEncoder().encode(JSON.stringify(data())).length : 0;
  const projectThreads = () => Object.values(data().sessions).filter((s) => !!s.project).length;
  const label = () => (ready() ? "备份当前工作区" : "导出未读取的记录");
  const save = async () => {
    try {
      const text = ready() ? JSON.stringify(data()) : unreadable() || "";
      status.set(await exportText(text, "json"));
    } catch (e) {
      status.set(String(e));
    }
  };
  async function retry() {
    if (ready()) {
      if (!(await flush())) return;
      close();
      return;
    }
    if (web) {
      await autoConnect();
      if (ready()) close();
    } else {
      close();
      show("connect");
    }
  }
  return (
    <View>
      <If when={storageError()}>
        <Explain>{storageError()}</Explain>
      </If>
      <If when={ready()}>
        <Text style={{ fontSize: 15, color: ink, margin: 10 }}>
          {projectThreads()} 条聊天 · {data().sources.length} 份资料 · {(bytes / 1048576).toFixed(2)} MiB
        </Text>
        <Explain>
          本地只保存项目、来源、草稿、显示名和会话归属；消息与工具历史只从 Peri
          读取，刷新或重开后重新拉取。
        </Explain>
      </If>
      <Explain>备份只包含本地设置、草稿和附件正文，不含聊天消息、工具记录和本机配对码。请妥善保管。</Explain>
      <Primary label={label()} on={() => void save()} />
      <If when={status()}>
        <Text style={{ fontSize: 13, margin: 10, color: ink, userSelect: "text" }}>{status()}</Text>
      </If>
      <If when={storageError()}>
        <Rule />
        <Action label="重试存储" icon="refresh-cw" on={() => void retry()} />
      </If>
    </View>
  );
}
