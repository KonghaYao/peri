import { Scroll, Text, View, signal } from "nsh";
import type { ToolEntry } from "../domain";
import { Icon, gray, hover, ink, muted, row } from "./controls";

const statusText = (status: ToolEntry["status"]) =>
  status === "completed"
    ? "完成"
    : status === "failed"
      ? "失败"
      : status === "cancelled"
        ? "已取消"
        : status === "pending"
          ? "等待"
          : "运行中";

const statusColor = (status: ToolEntry["status"]) =>
  status === "completed"
    ? "#24a575"
    : status === "failed"
      ? "#c0442f"
      : status === "cancelled"
        ? "#9a9a9a"
        : status === "pending"
          ? "#b08a44"
          : "#4d7fd0";

const originalName = (name: string) =>
  name.startsWith("mcp__workspace__") ? name.slice("mcp__workspace__".length) : name;

function displayName(name: string) {
  const original = originalName(name);
  if (original === "Bash") return "Shell";
  if (original === "folder_operations") return "Folder";
  return name;
}

function short(value: string, limit: number) {
  const chars = Array.from(value);
  return chars.length > limit ? chars.slice(0, limit).join("") + "…" : value;
}

function summarize(tool: ToolEntry) {
  const name = originalName(tool.name);
  const input = tool.rawInput;
  if (name === "TodoWrite") {
    const count = tool.todos?.length ?? 0;
    return count ? count + " 项待办" : "";
  }
  if (!input || typeof input !== "object") return typeof input === "string" ? short(input, 120) : "";
  const row = input as Record<string, unknown>;
  const text = (key: string) => (typeof row[key] === "string" ? (row[key] as string) : "");
  if (name === "Bash") return short(text("command"), 400);
  if (name === "Read" || name === "Write" || name === "Edit") return text("file_path") || text("path");
  if (name === "Glob" || name === "Grep") {
    const pattern = text("pattern") || text("query");
    return pattern ? 'pattern: "' + short(pattern, 200) + '"' : "";
  }
  if (name === "folder_operations") return (text("operation") + " " + text("folder_path")).trim();
  if (name === "WebSearch") {
    const query = text("query");
    return query ? 'query: "' + short(query, 60) + '"' : "";
  }
  if (name === "WebFetch") return text("url");
  if (name === "ToolInvoke" || name === "ExecuteExtraTool") return text("name") || text("tool_name");
  const first = Object.values(row).find((value) => typeof value === "string");
  return typeof first === "string" ? short(first, 120) : "";
}

function duration(ms: number | undefined) {
  if (ms == null) return "";
  if (ms < 1000) return Math.round(ms) + "ms";
  if (ms < 60_000) return (ms / 1000).toFixed(1) + "s";
  const minutes = Math.floor(ms / 60_000);
  return minutes + "m " + Math.round((ms % 60_000) / 1000) + "s";
}

function meta(tool: ToolEntry) {
  return [
    tool.executionStatus && tool.executionStatus !== "completed" ? "状态 " + tool.executionStatus : "",
    tool.exitCode != null ? "exit " + tool.exitCode : "",
    tool.taskId ? "任务 " + short(tool.taskId, 12) : "",
  ]
    .filter(Boolean)
    .join(" · ");
}

export function ToolCard(p: { tool: () => ToolEntry }) {
  const open = signal(false);
  const tool = () => p.tool();
  const output = () => tool().output ?? "";
  const todo = () => tool().todos ?? [];
  const changes = () => tool().changes ?? [];
  const failed = () => tool().isError === true || tool().status === "failed";
  const command = () => {
    if (originalName(tool().name) !== "Bash") return "";
    const input = tool().rawInput;
    return input && typeof input === "object" && typeof (input as { command?: unknown }).command === "string"
      ? ((input as { command: string }).command)
      : "";
  };
  return (
    <View
      style={{
        borderWidth: 1,
        borderColor: failed() ? "#f0d4cc" : "#e8e8e8",
        backgroundColor: failed() ? "#fffafa" : "#fbfbfb",
        borderRadius: 12,
        padding: 10,
        gap: 7,
      }}
    >
      <View
        role="button"
        accessibilityLabel={"工具 " + displayName(tool().name) + " · " + statusText(tool().status)}
        class={hover}
        onPress={() => open.update((value) => !value)}
        style={{ ...row, gap: 8, borderRadius: 8, minHeight: 22 }}
      >
        <View
          style={{
            width: 7,
            height: 7,
            borderRadius: 4,
            backgroundColor: statusColor(tool().status),
            flexShrink: 0,
          }}
        />
        <Text
          style={{
            fontSize: 14,
            fontWeight: 550,
            color: failed() ? "#b52b22" : ink,
            flexShrink: 0,
            numberOfLines: 1,
          }}
        >
          {displayName(tool().name)}
        </Text>
        <Text style={{ fontSize: 12.5, color: gray, flex: 1, numberOfLines: 1 }}>{summarize(tool())}</Text>
        <If when={duration(tool().durationMs)}>
          <Text style={{ fontSize: 11.5, color: muted }}>{duration(tool().durationMs)}</Text>
        </If>
        <Icon name={open() ? "chevron-down" : "chevron-right"} size={14} color={muted} />
      </View>

      <If when={command()}>
        <Text
          style={{
            fontSize: 12.5,
            lineHeight: 19,
            color: ink,
            userSelect: "text",
            fontFamily: "Menlo, ui-monospace, monospace",
            backgroundColor: "#f3f3f3",
            borderRadius: 8,
            paddingHorizontal: 8,
            paddingVertical: 5,
            numberOfLines: open() ? undefined : 2,
          }}
        >
          {"$ " + command()}
        </Text>
      </If>

      <If when={todo().length}>
        <View style={{ gap: 3, paddingLeft: 15 }}>
          <Each of={todo()} key={(item) => item.content + item.status}>
            {(item) => (
              <View style={{ ...row, gap: 6 }}>
                <Text
                  style={{
                    fontSize: 12.5,
                    color:
                      item().status === "completed" ? "#24a575" : item().status === "in_progress" ? "#4d7fd0" : muted,
                  }}
                >
                  {item().status === "completed" ? "✓" : item().status === "in_progress" ? "◐" : "○"}
                </Text>
                <Text
                  style={{
                    fontSize: 12.5,
                    color: item().status === "completed" ? muted : ink,
                    flex: 1,
                    numberOfLines: 2,
                  }}
                >
                  {item().content}
                </Text>
              </View>
            )}
          </Each>
        </View>
      </If>

      <If when={changes().length}>
        <View style={{ gap: 3, paddingLeft: 15 }}>
          <Each of={changes()} key={(change) => change.path + change.added + change.removed}>
            {(change) => (
              <View style={{ ...row, gap: 8 }}>
                <Text style={{ fontSize: 12, color: ink, flex: 1, numberOfLines: 1 }}>
                  {change().path || "变更"}
                </Text>
                <Text style={{ fontSize: 11.5, color: "#24a575" }}>+{change().added}</Text>
                <Text style={{ fontSize: 11.5, color: "#c0442f" }}>−{change().removed}</Text>
              </View>
            )}
          </Each>
        </View>
      </If>

      <If when={(tool().images ?? 0) + (tool().imagesOmitted ?? 0) > 0}>
        <Text style={{ fontSize: 11.5, color: muted, paddingLeft: 15 }}>
          {"图片 × " + (tool().images ?? 0)}
          {tool().imagesOmitted ? " · 另有 " + tool().imagesOmitted + " 张未展示" : ""}
        </Text>
      </If>

      <If when={output()}>
        <If
          when={open()}
          else={
            <Text
              style={{
                fontSize: 12.5,
                lineHeight: 19,
                color: failed() ? "#ad4325" : "#3b3b3b",
                userSelect: "text",
                numberOfLines: 4,
                paddingLeft: 15,
                fontFamily: "Menlo, ui-monospace, monospace",
              }}
            >
              {output()}
            </Text>
          }
        >
          <Scroll
            style={{ maxHeight: 240, backgroundColor: "#f3f3f3", borderRadius: 9 }}
            contentStyle={{ padding: 8 }}
          >
            <Text
              style={{
                fontSize: 12.5,
                lineHeight: 19,
                color: failed() ? "#ad4325" : "#3b3b3b",
                userSelect: "text",
                fontFamily: "Menlo, ui-monospace, monospace",
              }}
            >
              {output()}
            </Text>
          </Scroll>
        </If>
      </If>

      <If when={failed() && !output()}>
        <Text style={{ fontSize: 12.5, color: "#ad4325", paddingLeft: 15 }}>工具执行失败</Text>
      </If>
      <If when={meta(tool())}>
        <Text style={{ fontSize: 11.5, color: muted, paddingLeft: 15 }}>{meta(tool())}</Text>
      </If>
      <If when={tool().inputTruncated || tool().outputTruncated}>
        <Text style={{ fontSize: 11.5, color: muted, paddingLeft: 15 }}>
          {tool().outputTruncated ? "输出过长，已截断" : "参数过长，已截断"}
        </Text>
      </If>
    </View>
  );
}
