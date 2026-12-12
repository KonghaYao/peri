import { signal, View } from "nsh";
import { api, guarded, pending, session } from "../api";
import { busy, show, visit } from "../store";
import { type Plugin } from "../domain";
import { Action, Explain, Primary, Rule } from "./form";

type Installation = Plugin & {
  scope: string | null;
  nextEnabled: boolean;
  toggleSupported: boolean;
};
const area = (s: string | null) =>
  s === "user" ? "用户" : s === "project" ? "项目" : s === "local" ? "本地" : "其他";
const state = (v: boolean) => (v ? "启用" : "停用");

export function PluginSettings() {
  const items = signal<Installation[]>([]);
  const chosen = signal<Installation | null>(null);
  const status = signal("");
  const sessionId = session(),
    page = visit();
  function checkSession() {
    if (!sessionId || sessionId !== session() || page !== visit())
      throw Error("会话已切换，请重新打开插件面板");
  }
  function load() {
    void guarded(async () => {
      checkSession();
      const list = await api<Installation[]>("installations", { sessionId });
      if (page === visit()) items.set(list);
    });
  }
  function save(p: Installation) {
    if (p !== chosen() || !p.toggleSupported) return;
    const { id, scope } = p;
    const enabled = !p.nextEnabled;
    void guarded(async () => {
      checkSession();
      const saved = await api<{ id: string; scope: string; enabled: boolean }>("configurePlugin", {
        sessionId,
        id,
        scope,
        enabled,
      });
      if (saved.id !== id || saved.scope !== scope || saved.enabled !== enabled)
        throw Error("Peri 返回的插件配置不匹配，请重新读取确认。");
      if (page !== visit()) return;
      items.update((rows) => rows.map((row) => (row === p ? { ...row, nextEnabled: enabled } : row)));
      chosen.set(null);
      status.set("已保存 · " + p.name + " 将在重新加载后" + state(enabled));
    });
  }
  function detail(p: Installation) {
    return [
      p.version,
      p.enabled ? "已加载" : "未加载",
      p.nextEnabled !== p.enabled ? "重载后" + state(p.nextEnabled) : "",
      p.toggleSupported ? "" : "只读",
    ]
      .filter(Boolean)
      .join(" · ");
  }
  function select(p: Installation) {
    status.set("");
    pending.set("");
    chosen.set(p);
  }
  load();
  return (
    <View>
      <If
        when={chosen()}
        else={
          <View>
            <Explain>
              管理本机已安装插件。更改会写入 Peri 配置，重启本机服务后生效。当前已加载的插件本轮仍可使用。
            </Explain>
            <If when={status()}>
              <Explain>{status()}</Explain>
            </If>
            <Each of={items()}>
              {(p) => (
                <Action
                  label={p().name + " · " + area(p().scope)}
                  icon="plugin"
                  detail={detail(p())}
                  disabled={!p().toggleSupported || busy()}
                  on={() => select(p())}
                />
              )}
            </Each>
            <If when={!items().length && !pending() && !busy()}>
              <Explain>当前会话未加载插件。</Explain>
            </If>
            <Rule />
            <Action label="返回本轮插件" icon="chevron-left" on={() => show("plugins")} disabled={busy()} />
          </View>
        }
      >
        {(item) => (
          <View>
            <Explain>
              将{state(!item().nextEnabled)}「{item().id}」的{area(item().scope)}级安装。
              {item().scope === "user" ? "该用户的其他工作区也会受到影响。" : "该设置影响对应工作区。"}
            </Explain>
            <Explain>
              这会更新磁盘配置。重启后已停用的插件可能不再列出，可在 Peri 本机设置中重新启用。
            </Explain>
            <Primary label={"确认" + state(!item().nextEnabled)} on={() => save(item())} disabled={busy()} />
            <Action
              label="保持不变"
              on={() => {
                chosen.set(null);
                pending.set("");
              }}
              disabled={busy()}
            />
          </View>
        )}
      </If>
      <If when={busy()}>
        <Explain>{chosen() ? "正在保存…" : "正在读取安装记录…"}</Explain>
      </If>
      <If when={pending()}>
        <Action
          label="重新读取"
          detail={pending()}
          icon="refresh-cw"
          on={() => {
            chosen.set(null);
            load();
          }}
        />
      </If>
    </View>
  );
}
