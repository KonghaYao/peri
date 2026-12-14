import { signal, View } from "nsh";
import { close, show } from "../../state/shell";
import { data, change, flush } from "../../state/workspace";
import { Action, Field, Primary, Rule } from "../shared/form";

export function Profile() {
  const name = signal(data().profile);
  const submit = () => {
    if (name().trim()) {
      change({ profile: name().trim().slice(0, 40) });
      flush();
      close();
    }
  };
  return (
    <View>
      <Field label="本地显示名" value={name()} set={name.set} submit={submit} />
      <Primary label="保存" on={submit} />
      <Rule />
      <Action label="连接管理" on={() => show("connect")} icon="plug" />
      <Action label="归档聊天" on={() => show("archive")} icon="archive" />
      <Action label="本地数据" on={() => show("storage")} icon="files" />
      <Action label="快捷键与帮助" on={() => show("help")} icon="book-open" />
    </View>
  );
}
export function More() {
  return (
    <View>
      <Action label="新建项目" icon="folder-plus" on={() => show("project")} />
      <Action label="搜索聊天" icon="search" on={() => show("search")} />
      <Action label="Peri 会话" icon="clock-3" on={() => show("history")} />
      <Action label="已归档" icon="archive" on={() => show("archive")} />
      <Rule />
      <Action label="会话工具" icon="plug" on={() => show("tools")} />
      <Action label="连接管理" icon="plug" on={() => show("connect")} />
      <Action label="打开桌面应用" icon="monitor" on={() => show("desktop")} />
      <Action label="快捷键与帮助" icon="book-open" on={() => show("help")} />
    </View>
  );
}
