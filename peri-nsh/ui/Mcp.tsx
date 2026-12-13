import { Text, View, signal } from "nsh";
import { ServerError, mcpServers, session } from "../api";
import type {
  McpControl,
  McpRegistry,
  McpResource,
  McpServer,
  McpSubscriptions,
  McpTool,
} from "../domain";
import { visit } from "../store";
import { Action, Explain } from "./form";
import { Empty, Icon, gray, hover, ink, line, muted, row } from "./controls";

type LoadState = "loading" | "ready" | "error";
type Tone = "ok" | "warn" | "bad" | "neutral";
type Dict = Record<string, unknown>;

const mono = "Menlo, ui-monospace, monospace";
const card = { borderWidth: 1, borderColor: line, borderRadius: 14, marginHorizontal: 6, marginVertical: 6, padding: 12, gap: 10, backgroundColor: "#fcfcfc" };

const tone: Record<Tone, { background: string; border: string; color: string }> = {
  ok: { background: "#eef8f2", border: "#cfe9da", color: "#1c7c56" },
  warn: { background: "#fff8ec", border: "#ecd8b8", color: "#8a5a00" },
  bad: { background: "#fdf0ee", border: "#f0d4cc", color: "#b52b22" },
  neutral: { background: "#f4f4f4", border: "#e8e8e8", color: gray },
};

const isRecord = (value: unknown): value is Dict =>
  typeof value === "object" && value !== null && !Array.isArray(value);

const asDict = (value: unknown): Dict => (isRecord(value) ? value : {});

const scalar = (value: unknown) => {
  if (value === undefined || value === null) return "无";
  if (typeof value === "string") return value || "空字符串";
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  return "";
};

const statusOf = (value: string) => {
  switch (value) {
    case "connected":
      return { label: "已连接", tone: "ok" as Tone };
    case "failed":
      return { label: "连接失败", tone: "bad" as Tone };
    case "disconnected":
      return { label: "已断开", tone: "neutral" as Tone };
    case "disabled":
      return { label: "已停用", tone: "neutral" as Tone };
    case "skipped":
      return { label: "已跳过", tone: "warn" as Tone };
    case "uninitialized":
      return { label: "未初始化", tone: "warn" as Tone };
    default:
      return { label: value || "未知状态", tone: "neutral" as Tone };
  }
};

const oauthOf = (value: string) => {
  switch (value) {
    case "authorized":
      return { label: "已授权", tone: "ok" as Tone };
    case "needs_authorization":
      return { label: "需要授权", tone: "warn" as Tone };
    case "none":
      return { label: "无需授权", tone: "neutral" as Tone };
    default:
      return { label: value || "未知授权状态", tone: "neutral" as Tone };
  }
};

const reasonText = (value: string) => {
  const label =
    value === "session_policy"
      ? "当前会话策略禁止"
      : value === "unsupported"
        ? "宿主不支持"
        : value === "unavailable"
          ? "宿主未提供"
          : "";
  return label ? label + "（" + value + "）" : value;
};

function Badge(p: { text: string; tone?: Tone }) {
  const style = tone[p.tone ?? "neutral"];
  return (
    <View
      style={{
        ...row,
        borderWidth: 1,
        borderColor: style.border,
        backgroundColor: style.background,
        borderRadius: 9,
        paddingHorizontal: 7,
        height: 21,
      }}
    >
      <Text style={{ fontSize: 11, fontWeight: 550, color: style.color, numberOfLines: 1 }}>{p.text}</Text>
    </View>
  );
}

function Field(p: { label: string; value: string; code?: boolean; danger?: boolean }) {
  return (
    <View style={{ ...row, alignItems: "flex-start", gap: 10, paddingVertical: 2 }}>
      <Text style={{ width: 78, flexShrink: 0, fontSize: 11.5, lineHeight: 19, color: muted }}>{p.label}</Text>
      <Text
        style={{
          flex: 1,
          fontSize: 12.5,
          lineHeight: 19,
          color: p.danger ? "#b52b22" : ink,
          userSelect: "text",
          ...(p.code ? { fontFamily: mono } : {}),
        }}
      >
        {p.value}
      </Text>
    </View>
  );
}

function Note(p: { children: string }) {
  return <Text style={{ fontSize: 12, lineHeight: 19, color: muted, paddingLeft: 1 }}>{p.children}</Text>;
}

function Head(p: { title: string; note?: string }) {
  return (
    <View style={{ ...row, gap: 8, marginTop: 2 }}>
      <Text style={{ fontSize: 12.5, fontWeight: 600, color: ink }}>{p.title}</Text>
      <If when={p.note}>
        <Text style={{ fontSize: 11.5, color: muted, flexShrink: 1 }}>{p.note}</Text>
      </If>
    </View>
  );
}

function Divider() {
  return <View style={{ height: 1, backgroundColor: line, marginVertical: 1 }} />;
}

// Unknown extension values are rendered as labeled rows or bullet lists. The
// page never prints object literals, so new host fields remain readable.
function Value(p: { value: unknown }) {
  const value = p.value;
  if (Array.isArray(value)) {
    const items = value.map((item, index) => ({ item, key: String(index) }));
    return (
      <View style={{ gap: 3 }}>
        <If when={!items.length}>
          <Text style={{ fontSize: 12, color: muted }}>空列表</Text>
        </If>
        <Each of={items} key={(item) => item.key}>
          {(item) => (
            <View style={{ ...row, alignItems: "flex-start", gap: 6 }}>
              <Text style={{ fontSize: 12, lineHeight: 19, color: muted }}>•</Text>
              <View style={{ flex: 1 }}>
                <Value value={item().item} />
              </View>
            </View>
          )}
        </Each>
      </View>
    );
  }
  if (isRecord(value)) {
    const entries = Object.entries(value);
    return (
      <View style={{ gap: 3 }}>
        <If when={!entries.length}>
          <Text style={{ fontSize: 12, color: muted }}>空对象</Text>
        </If>
        <Each of={entries} key={(entry) => entry[0]}>
          {(entry) => (
            <View style={{ ...row, alignItems: "flex-start", gap: 8 }}>
              <Text style={{ width: 112, flexShrink: 0, fontSize: 11.5, lineHeight: 19, color: muted }}>
                {entry()[0]}
              </Text>
              <View style={{ flex: 1 }}>
                <Value value={entry()[1]} />
              </View>
            </View>
          )}
        </Each>
      </View>
    );
  }
  return (
    <Text style={{ fontSize: 12.5, lineHeight: 19, color: ink, userSelect: "text" }}>{scalar(value)}</Text>
  );
}

function Extras(p: { label: string; value: Dict }) {
  return (
    <View style={{ gap: 3, paddingLeft: 1 }}>
      <Text style={{ fontSize: 11.5, color: muted }}>{p.label}</Text>
      <Value value={p.value} />
    </View>
  );
}

function schemaType(value: unknown) {
  if (typeof value === "string") return value;
  if (Array.isArray(value)) {
    const names = value.filter((item): item is string => typeof item === "string");
    return names.length ? names.join(" | ") : "未知类型";
  }
  return "未知类型";
}

function Param(p: { name: string; schema: Dict; required: boolean }) {
  const text = p.schema;
  const desc = typeof text.description === "string" ? text.description : "";
  return (
    <View style={{ gap: 1, paddingLeft: 2 }}>
      <View style={{ ...row, flexWrap: "wrap", gap: 6 }}>
        <Text style={{ fontSize: 12, fontWeight: 550, color: ink, fontFamily: mono, userSelect: "text" }}>
          {p.name}
        </Text>
        <Text style={{ fontSize: 11.5, color: gray }}>{schemaType(text.type)}</Text>
        <Text style={{ fontSize: 11.5, color: p.required ? "#8a5a00" : muted }}>
          {p.required ? "必填" : "可选"}
        </Text>
        <If when={Array.isArray(text.enum) && text.enum.length > 0}>
          <Text style={{ fontSize: 11.5, color: muted }}>
            {"取值 " + (text.enum as unknown[]).map((item) => scalar(item)).join(" / ")}
          </Text>
        </If>
      </View>
      <If when={desc}>
        <Text style={{ fontSize: 11.5, lineHeight: 18, color: gray }}>{desc}</Text>
      </If>
    </View>
  );
}

function Params(p: { schema: unknown }) {
  const schema = p.schema;
  if (!isRecord(schema)) {
    return <Note>参数结构不可读。</Note>;
  }
  const props = isRecord(schema.properties) ? Object.entries(schema.properties) : null;
  if (!props) {
    return (
      <View style={{ gap: 2 }}>
        <Text style={{ fontSize: 11.5, color: muted }}>参数结构</Text>
        <Value value={schema} />
      </View>
    );
  }
  const required = new Set(
    Array.isArray(schema.required) ? schema.required.filter((item): item is string => typeof item === "string") : [],
  );
  return (
    <View style={{ gap: 5, paddingTop: 2 }}>
      <Text style={{ fontSize: 11.5, color: muted }}>
        {props.length ? "参数 · " + props.length : "参数 · 无"}
      </Text>
      <If when={props.length === 0}>
        <Note>该工具未声明入参。</Note>
      </If>
      <Each of={props} key={(entry) => entry[0]}>
        {(entry) => (
          <Param
            name={entry()[0]}
            schema={asDict(entry()[1])}
            required={required.has(entry()[0])}
          />
        )}
      </Each>
    </View>
  );
}

const toolKnown = new Set(["name", "description", "inputSchema"]);

function Tool(p: { tool: McpTool }) {
  const t = p.tool;
  const extra = Object.entries(t as unknown as Dict).filter(([key]) => !toolKnown.has(key));
  return (
    <View
      style={{
        borderWidth: 1,
        borderColor: "#ededed",
        borderRadius: 10,
        backgroundColor: "#fafafa",
        paddingHorizontal: 9,
        paddingVertical: 7,
        gap: 4,
      }}
    >
      <Text style={{ fontSize: 13, fontWeight: 600, color: ink, fontFamily: mono, userSelect: "text" }}>
        {t.name || "未命名工具"}
      </Text>
      <If when={t.description}>
        <Text style={{ fontSize: 12, lineHeight: 19, color: gray }}>{t.description}</Text>
      </If>
      <If when={t.inputSchema !== undefined}>
        <Params schema={t.inputSchema} />
      </If>
      <If when={extra.length > 0}>
        <Extras label="其他字段" value={Object.fromEntries(extra)} />
      </If>
    </View>
  );
}

const resourceKnown = new Set(["uri", "name", "description", "mimeType"]);

function Resource(p: { resource: McpResource }) {
  const r = p.resource;
  const extra = Object.entries(r as unknown as Dict).filter(([key]) => !resourceKnown.has(key));
  return (
    <View
      style={{
        borderWidth: 1,
        borderColor: "#ededed",
        borderRadius: 10,
        backgroundColor: "#fafafa",
        paddingHorizontal: 9,
        paddingVertical: 7,
        gap: 3,
      }}
    >
      <Text style={{ fontSize: 12.5, color: ink, fontFamily: mono, userSelect: "text" }}>
        {r.uri || "未提供 URI"}
      </Text>
      <If when={r.name}>
        <Text style={{ fontSize: 12.5, color: ink }}>{r.name}</Text>
      </If>
      <If when={r.mimeType}>
        <Text style={{ fontSize: 11.5, color: muted }}>{"MIME " + r.mimeType}</Text>
      </If>
      <If when={r.description}>
        <Text style={{ fontSize: 12, lineHeight: 19, color: gray }}>{r.description}</Text>
      </If>
      <If when={extra.length > 0}>
        <Extras label="其他字段" value={Object.fromEntries(extra)} />
      </If>
    </View>
  );
}

function Capability(p: { label: string; subscribed: boolean }) {
  return (
    <View style={{ ...row, gap: 10 }}>
      <Text style={{ flex: 1, fontSize: 12.5, color: ink }}>{p.label}</Text>
      <Badge text={p.subscribed ? "已订阅" : "未订阅"} tone={p.subscribed ? "ok" : "neutral"} />
    </View>
  );
}

function Subscription(p: { value?: McpSubscriptions | null }) {
  const s = p.value;
  if (!s) return <Note>未配置订阅。</Note>;
  const resources = s.resources ?? [];
  const none = !resources.length && !s.toolsListChanged && !s.promptsListChanged && !s.resourcesListChanged;
  return (
    <View style={{ gap: 6 }}>
      <If when={none}>
        <Note>未启用任何订阅。</Note>
      </If>
      <Each of={resources} key={(uri) => uri}>
        {(uri) => (
          <View style={{ ...row, gap: 10 }}>
            <View style={{ flex: 1, gap: 1 }}>
              <Text style={{ fontSize: 11.5, color: muted }}>资源更新</Text>
              <Text style={{ fontSize: 12.5, color: ink, fontFamily: mono, userSelect: "text" }}>{uri()}</Text>
            </View>
            <Badge text="已订阅" tone="ok" />
          </View>
        )}
      </Each>
      <Capability label="工具列表变化" subscribed={!!s.toolsListChanged} />
      <Capability label="提示词列表变化" subscribed={!!s.promptsListChanged} />
      <Capability label="资源列表变化" subscribed={!!s.resourcesListChanged} />
    </View>
  );
}

function Control(p: { value?: McpControl }) {
  const control = p.value;
  if (!control) return <Note>宿主未提供控制信息。</Note>;
  return (
    <View style={{ gap: 6 }}>
      <View style={{ ...row, gap: 10 }}>
        <Text style={{ flex: 1, fontSize: 12.5, color: ink }}>重启</Text>
        <Badge text={control.restart ? "可用" : "不可用"} tone={control.restart ? "ok" : "neutral"} />
      </View>
      <View style={{ ...row, gap: 10 }}>
        <Text style={{ flex: 1, fontSize: 12.5, color: ink }}>停止</Text>
        <Badge text={control.stop ? "可用" : "不可用"} tone={control.stop ? "ok" : "neutral"} />
      </View>
      <If when={control.unavailableReason}>
        <Field label="不可用原因" value={reasonText(control.unavailableReason!)} />
      </If>
    </View>
  );
}

function Registry(p: { value?: McpRegistry | null }) {
  const registry = p.value;
  if (!registry) return <Note>未通过 Registry 安装。</Note>;
  return (
    <View style={{ gap: 1 }}>
      <Field label="名称" value={registry.name || "未提供"} />
      <Field label="版本" value={registry.version || "未提供"} />
      <Field label="地址" value={registry.registry || "未提供"} code />
    </View>
  );
}

const serverKnown = new Set([
  "name",
  "transport",
  "connectionStatus",
  "oauthStatus",
  "activeFlowId",
  "toolsCount",
  "tools",
  "resourcesCount",
  "resources",
  "subscriptions",
  "version",
  "connectedAt",
  "protocolVersion",
  "errorSummary",
  "url",
  "registry",
  "control",
  // 来源归属不在本页展示，见产品约束。
  "source",
]);

function More(p: { server: McpServer }) {
  const open = signal(false);
  const s = p.server;
  const extra = Object.entries(s as unknown as Dict).filter(([key]) => !serverKnown.has(key));
  return (
    <View style={{ gap: 3 }}>
      <View
        role="button"
        accessibilityLabel="更多信息"
        class={hover}
        onPress={() => open.update((value) => !value)}
        style={{ ...row, gap: 6, borderRadius: 8, minHeight: 26 }}
      >
        <Text style={{ flex: 1, fontSize: 12.5, color: gray }}>更多信息</Text>
        <Icon name={open() ? "chevron-down" : "chevron-right"} size={14} color={muted} />
      </View>
      <If when={open()}>
        <View style={{ gap: 1, paddingTop: 2 }}>
          <Field label="连接状态" value={s.connectionStatus || "未知"} />
          <Field label="授权状态" value={s.oauthStatus || "未知"} />
          <Field label="授权流程" value={s.activeFlowId || "无活动授权流程"} code />
          <Field label="工具计数" value={s.toolsCount == null ? "未知" : String(s.toolsCount)} />
          <Field label="资源计数" value={s.resourcesCount == null ? "未知" : String(s.resourcesCount)} />
          <If when={extra.length > 0}>
            <Extras label="扩展字段" value={Object.fromEntries(extra)} />
          </If>
        </View>
      </If>
    </View>
  );
}

function Server(p: { server: McpServer }) {
  const s = p.server;
  const status = statusOf(s.connectionStatus);
  const oauth = oauthOf(s.oauthStatus);
  const tools = s.tools ?? [];
  const resources = s.resources ?? [];
  const toolLimit = signal(5);
  const resourceLimit = signal(5);
  const moreTools = () => tools.length > 5;
  const moreResources = () => resources.length > 5;
  return (
    <View style={card}>
      <View style={{ ...row, alignItems: "flex-start", gap: 9 }}>
        <View
          style={{
            width: 30,
            height: 30,
            borderRadius: 9,
            backgroundColor: "#f1f4f8",
            ...row,
            justifyContent: "center",
            flexShrink: 0,
          }}
        >
          <Icon name="plug" size={17} color={status.tone === "bad" ? "#b52b22" : ink} />
        </View>
        <View style={{ flex: 1, gap: 5 }}>
          <Text style={{ fontSize: 15, fontWeight: 600, lineHeight: 21, color: ink, numberOfLines: 2 }}>
            {s.name || "未命名服务器"}
          </Text>
          <View style={{ ...row, flexWrap: "wrap", gap: 5 }}>
            <Badge text={status.label} tone={status.tone} />
            <Badge text={oauth.label} tone={oauth.tone} />
            <Badge text={s.transport || "未知传输"} />
          </View>
        </View>
      </View>

      <View style={{ gap: 1 }}>
        <Field label="版本" value={s.version || "未知"} />
        <Field label="协议版本" value={s.protocolVersion || "未协商"} />
        <Field label="连接时间" value={s.connectedAt || "尚未连接"} />
        <If when={s.url}>
          <Field label="URL" value={s.url!} code />
        </If>
      </View>

      <If when={s.errorSummary}>
        <View
          style={{
            borderWidth: 1,
            borderColor: "#f0d4cc",
            backgroundColor: "#fffafa",
            borderRadius: 10,
            paddingHorizontal: 9,
            paddingVertical: 7,
            gap: 2,
          }}
        >
          <Text style={{ fontSize: 11.5, color: "#b52b22" }}>上次错误</Text>
          <Text style={{ fontSize: 12.5, lineHeight: 19, color: "#b52b22", userSelect: "text" }}>
            {s.errorSummary}
          </Text>
        </View>
      </If>

      <Divider />
      <Head
        title={"工具 · " + (s.toolsCount == null ? "未知" : s.toolsCount)}
        note={tools.length && tools.length < (s.toolsCount ?? 0) ? "预览 " + tools.length + " 个" : ""}
      />
      <If when={!tools.length}>
        <Note>{s.toolsCount ? "宿主未提供工具详情。" : "未声明工具。"}</Note>
      </If>
      <Each of={tools.slice(0, toolLimit())} key={(tool) => tool.name}>
        {(tool) => <Tool tool={tool()} />}
      </Each>
      <If when={moreTools()}>
        <View
          role="button"
          accessibilityLabel={toolLimit() > 5 ? "收起工具" : "显示全部工具"}
          class={hover}
          onPress={() => toolLimit.update((value) => (value > 5 ? 5 : tools.length))}
          style={{ ...row, gap: 6, borderRadius: 8, minHeight: 26 }}
        >
          <Text style={{ flex: 1, fontSize: 12, color: "#2069d0" }}>
            {toolLimit() > 5 ? "收起工具" : "显示全部 " + tools.length + " 个工具"}
          </Text>
          <Icon name={toolLimit() > 5 ? "chevron-down" : "chevron-right"} size={14} color={muted} />
        </View>
      </If>

      <Divider />
      <Head
        title={"资源 · " + (s.resourcesCount == null ? "未知" : s.resourcesCount)}
        note={resources.length && resources.length < (s.resourcesCount ?? 0) ? "预览 " + resources.length + " 个" : ""}
      />
      <If when={!resources.length}>
        <Note>{s.resourcesCount ? "宿主未提供资源详情。" : "未声明资源。"}</Note>
      </If>
      <Each of={resources.slice(0, resourceLimit())} key={(resource) => resource.uri}>
        {(resource) => <Resource resource={resource()} />}
      </Each>
      <If when={moreResources()}>
        <View
          role="button"
          accessibilityLabel={resourceLimit() > 5 ? "收起资源" : "显示全部资源"}
          class={hover}
          onPress={() => resourceLimit.update((value) => (value > 5 ? 5 : resources.length))}
          style={{ ...row, gap: 6, borderRadius: 8, minHeight: 26 }}
        >
          <Text style={{ flex: 1, fontSize: 12, color: "#2069d0" }}>
            {resourceLimit() > 5 ? "收起资源" : "显示全部 " + resources.length + " 个资源"}
          </Text>
          <Icon name={resourceLimit() > 5 ? "chevron-down" : "chevron-right"} size={14} color={muted} />
        </View>
      </If>

      <Divider />
      <Head title="订阅" />
      <Subscription value={s.subscriptions} />

      <Divider />
      <Head title="服务器控制（只读）" />
      <Control value={s.control} />

      <Divider />
      <Head title="Registry" />
      <Registry value={s.registry} />

      <Divider />
      <More server={s} />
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
        Peri 当前活动会话的 MCP 服务器目录，只读。连接、工具、资源、订阅、控制和 Registry
        按结构化字段展示；URL 可能包含凭据，仅在此显示，不会写入日志。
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
        <Each of={servers()} key={(server) => server.name}>
          {(server) => <Server server={server()} />}
        </Each>
      </If>
    </View>
  );
}
