import { Text, View, signal } from "nsh";
import { ServerError, mcpServers, session } from "../api";
import type { McpServer } from "../domain";
import { visit } from "../store";
import { Action, Explain } from "./form";
import { Empty, ink, line, muted } from "./controls";

type LoadState = "loading" | "ready" | "error";

// Values stay as the host projected them: strings unquoted, null as `null`,
// arrays and objects as compact JSON. Nothing is hidden or renamed.
function shown(value: unknown) {
  if (value === undefined) return "null";
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  return JSON.stringify(value);
}

function list(value: unknown) {
  if (!Array.isArray(value)) return shown(value);
  return value.length ? value.map((item) => JSON.stringify(item)).join("\n") : "[]";
}

function Spec(p: { label: string; value: string }) {
  return (
    <View style={{ paddingHorizontal: 12, paddingVertical: 4, gap: 2 }}>
      <Text style={{ fontSize: 11.5, color: muted }}>{p.label}</Text>
      <Text style={{ fontSize: 12.5, lineHeight: 19, color: ink, userSelect: "text" }}>{p.value}</Text>
    </View>
  );
}

function Server(p: { server: McpServer; index: number }) {
  const s = p.server;
  return (
    <View
      style={{
        borderWidth: 1,
        borderColor: line,
        borderRadius: 14,
        marginHorizontal: 6,
        marginVertical: 5,
        paddingVertical: 6,
        backgroundColor: "#fcfcfc",
      }}
    >
      <Text style={{ fontSize: 14, fontWeight: 550, color: ink, paddingHorizontal: 12, paddingVertical: 3 }}>
        {"服务器 " + (p.index + 1)}
      </Text>
      <Spec label="name" value={shown(s.name)} />
      <Spec label="transport" value={shown(s.transport)} />
      <Spec label="connectionStatus" value={shown(s.connectionStatus)} />
      <Spec label="oauthStatus" value={shown(s.oauthStatus)} />
      <Spec label="toolsCount" value={shown(s.toolsCount)} />
      <Spec label="tools" value={list(s.tools)} />
      <Spec label="resourcesCount" value={shown(s.resourcesCount)} />
      <Spec label="resources" value={list(s.resources)} />
      <Spec label="subscriptions" value={shown(s.subscriptions ?? null)} />
      <Spec label="version" value={shown(s.version)} />
      <Spec label="connectedAt" value={shown(s.connectedAt)} />
      <Spec label="protocolVersion" value={shown(s.protocolVersion)} />
      <Spec label="errorSummary" value={shown(s.errorSummary)} />
      <Spec label="url" value={shown(s.url)} />
      <Spec label="registry" value={shown(s.registry ?? null)} />
      <Spec label="control" value={shown(s.control)} />
    </View>
  );
}

export function Mcp() {
  const servers = signal<McpServer[]>([]);
  const state = signal<LoadState>("loading");
  const error = signal("");
  const code = signal("");
  let sequence = 0;
  function load() {
    const page = visit();
    const run = ++sequence;
    const sessionId = session();
    state.set("loading");
    error.set("");
    code.set("");
    void mcpServers(sessionId)
      .then((result) => {
        if (page !== visit() || run !== sequence) return;
        servers.set(result.servers);
        state.set("ready");
      })
      .catch((e) => {
        if (page !== visit() || run !== sequence) return;
        error.set(e instanceof Error ? e.message : String(e));
        code.set(e instanceof ServerError ? e.code || "" : "");
        state.set("error");
      });
  }
  load();
  return (
    <View>
      <Explain>
        Peri 当前活动会话的 MCP 服务器目录，只读。字段由宿主投影；URL 可能包含凭据，仅在此显示，不会写入日志。
      </Explain>
      <If when={state() === "loading"}>
        <Explain>正在读取 MCP 服务器…</Explain>
      </If>
      <If when={state() === "error"}>
        <Explain>{error()}</Explain>
        <If when={code() === "PERI_SESSION"}>
          <Explain>
            MCP 服务器属于已打开的活动会话。请先在这个项目发送一条消息，或打开已接入 Peri
            的会话，然后重试。
          </Explain>
        </If>
        <Action label="重试" icon="refresh-cw" on={load} />
      </If>
      <If when={state() === "ready" && !servers().length}>
        <Empty
          icon="plug"
          title="没有 MCP 服务器"
          detail="Peri 当前会话没有返回 MCP 服务器。可在 Peri 配置中启用后重新加载。"
          label="重新加载"
          click={load}
        />
      </If>
      <If when={state() === "ready" && servers().length > 0}>
        <Text style={{ fontSize: 12.5, color: muted, marginHorizontal: 12, marginVertical: 7 }}>
          {"共 " + servers().length + " 个 MCP 服务器 · 只读"}
        </Text>
        <Each of={servers()} key={(s) => s.name}>
          {(s) => <Server server={s()} index={servers().indexOf(s())} />}
        </Each>
      </If>
    </View>
  );
}
