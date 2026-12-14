import { Text, View, cleanup, signal } from "nsh";
import { post } from "../../client/api";
import { thread } from "../../state/sessions";
import { Action, Explain, Section } from "../shared/form";
import { gray, ink } from "../shared/controls";

type Tool = { name: string; kind: "called" | "mcp"; description?: string };
export function Tools() {
  const id = thread()?.sessionId;
  const controller = new AbortController();
  cleanup(() => controller.abort());
  const tools = signal<Tool[]>([]);
  const error = signal("");
  const loading = signal(false);
  async function refresh() {
    if (loading()) return;
    error.set("");
    loading.set(true);
    try {
      const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(30000)]);
      const response = await post("tools", { sessionId: id }, signal);
      const result = await response.json() as { tools: Tool[] };
      if (!controller.signal.aborted) tools.set(result.tools);
    } catch (e) {
      if (!controller.signal.aborted) error.set(String(e));
    } finally {
      if (!controller.signal.aborted) loading.set(false);
    }
  }
  if (id) void refresh();
  return (
    <View>
      <Explain>这里列出当前会话已调用的工具和服务声明的 MCP 工具。每次需要授权时都会单独询问。</Explain>
      <If when={error()}>
        <Action label="重试" detail={error()} icon="refresh-cw" on={() => void refresh()} />
      </If>
      <If when={!error() && !tools().length}>
        <Explain>{!id ? "打开已有会话后，可以在这里查看工具。" : loading() ? "正在读取工具…" : "还没有可显示的工具。"}</Explain>
      </If>
      <Each of={tools()}>
        {(tool) => (
          <View>
            <Section title={tool().kind === "called" ? "已调用" : "MCP"} />
            <Text style={{ marginHorizontal: 12, color: ink, fontSize: 15, userSelect: "text" }}>{tool().name}</Text>
            <If when={tool().description}>
              <Text style={{ margin: 12, color: gray, fontSize: 13, lineHeight: 20 }}>{tool().description}</Text>
            </If>
          </View>
        )}
      </Each>
    </View>
  );
}
