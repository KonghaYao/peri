import { Scroll, Text, View, signal, effect } from "nsh";
import type { ToolEntry, ToolTodo } from "../../domain";
import { copy } from "../../client/system";
import { fail } from "../../state/shell";
import { Btn, Icon, accent, gray, hover, ink, line, muted, rail, row, danger, type Glyph } from "../shared/controls";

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

function executionLabel(value?: string) {
  switch (value) {
    case "completed":
    case undefined: return "";
    case "pending": return "等待执行";
    case "running":
    case "in_progress": return "执行中";
    case "failed": return "执行失败";
    case "cancelled": return "已取消";
    case "timeout":
    case "timed_out": return "执行超时";
    case "stopped": return "已停止";
    default: return value;
  }
}

const mono = "Menlo, ui-monospace, monospace";
const originalName = (name: string) => name.replace(/^mcp__(workspace|peri)__/, "");

function action(name: string) {
  switch (originalName(name)) {
    case "AskUserQuestion": return "询问你的选择";
    case "Bash": return "运行命令";
    case "TodoWrite": return "更新待办";
    case "Task":
    case "Agent": return "执行子任务";
    case "WebFetch": return "读取网页";
    case "WebSearch": return "搜索网页";
    case "Glob": return "查找文件";
    case "Grep": return "搜索内容";
    case "Read": return "读取文件";
    case "Write": return "写入文件";
    case "Edit": return "编辑文件";
    case "folder_operations": return "操作目录";
    default: return displayName(name);
  }
}

function symbol(name: string): Glyph {
  switch (originalName(name)) {
    case "Bash": return "terminal";
    case "TodoWrite": return "list-checks";
    case "Task":
    case "Agent": return "git-branch";
    case "WebFetch":
    case "WebSearch": return "globe";
    case "Glob":
    case "Grep": return "search";
    case "Read": return "file-text";
    case "Write":
    case "Edit": return "file-code";
    default: return "layers";
  }
}

function displayName(name: string) {
  const original = originalName(name);
  if (original === "Bash") return "Shell";
  if (original === "folder_operations") return "Folder";
  return original;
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
  if (name === "Task" || name === "Agent") return text("description") || text("prompt");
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

export function PlanRows(p: { items: ToolTodo[] }) {
  return (
    <View style={{ gap: 7 }}>
      <Each of={p.items}>
        {(item) => (
          <View style={{ ...row, gap: 8, alignItems: "flex-start" }}>
            <View style={{ paddingTop: 2 }}>
              <Icon
                name={item().status === "completed" ? "circle-check" : item().status === "in_progress" ? "circle-dot" : "clock-3"}
                color={item().status === "pending" ? muted : accent}
                size={15}
              />
            </View>
            <Text style={{
              color: item().status === "completed" ? muted : ink,
              fontSize: 13.5, lineHeight: 20, flex: 1, userSelect: "text",
            }}>
              {item().content}
            </Text>
          </View>
        )}
      </Each>
    </View>
  );
}

function Detail(p: { title: string; value: string; failed?: boolean }) {
  return (
    <View style={{ backgroundColor: rail, borderRadius: 8, paddingHorizontal: 10, paddingBottom: 8 }}>
      <View style={{ ...row, height: 32 }}>
        <Text style={{ color: gray, fontSize: 12, flex: 1 }}>{p.title}</Text>
        <Btn name={"复制" + p.title} icon="copy" size={14} height={26} width={26}
          color={gray} click={() => void copy(p.value).catch(fail)} />
      </View>
      <Scroll style={{ maxHeight: 240 }}>
        <Text style={{
          userSelect: "text", color: p.failed ? danger : ink,
          fontFamily: mono, fontSize: 13, lineHeight: 20,
        }}>{p.value}</Text>
      </Scroll>
    </View>
  );
}

// The input describes a requested substitution. It cannot establish that the
// file changed, a line number in the file or any content outside those strings.
function substitution(tool: ToolEntry) {
  if (originalName(tool.name) !== "Edit" || tool.inputTruncated) return;
  const input = tool.rawInput;
  if (!input || typeof input !== "object") return;
  const { old_string, new_string } = input as Record<string, unknown>;
  if (typeof old_string !== "string" || typeof new_string !== "string" || old_string === new_string) return;
  return { before: old_string, after: new_string };
}

function markedLines(text: string, marker: string) {
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  if (lines.length > 1 && lines[lines.length - 1] === "") {
    lines.pop();
    lines[lines.length - 1] += " ↵";
  }
  return lines.map((value) => marker + " " + value).join("\n");
}

function Replacement(p: { before: string; after: string }) {
  const style = { fontFamily: mono, fontSize: 13, lineHeight: 20, paddingVertical: 6, paddingHorizontal: 9 };
  return (
    <View style={{ gap: 5 }}>
      <Text style={{ fontSize: 12, color: muted }}>替换请求预览</Text>
      <Scroll style={{ maxHeight: 260, borderRadius: 8 }}>
        <If when={p.before}>
          <Text style={{ ...style, color: danger, backgroundColor: "#FEEDE9", userSelect: "text" }}>
            {markedLines(p.before, "−")}
          </Text>
        </If>
        <If when={p.after}>
          <Text style={{ ...style, color: accent, backgroundColor: "#E4F4E9", userSelect: "text" }}>
            {markedLines(p.after, "+")}
          </Text>
        </If>
      </Scroll>
    </View>
  );
}

const vacant: ToolEntry = { id: "", name: "", status: "completed" };

export function ToolCard(p: { tool: () => ToolEntry | undefined; live?: boolean; planVisible?: boolean }) {
  const open = signal(false);
  const tool = () => p.tool() ?? vacant;
  // Live patches replace the object but retain its call ID. Historical
  // owners may even reuse an ID across different turns.
  let owner: string | ToolEntry | undefined;
  effect(() => {
    const next = p.live ? p.tool()?.id : p.tool();
    if (owner !== next) open.set(false);
    owner = next;
  });
  const failed = () => !!tool().isError || tool().status === "failed";
  const state = () => statusText(failed() ? "failed" : tool().status);
  const input = () => {
    const value = tool().rawInput;
    return typeof value === "string" ? value : JSON.stringify(value, null, 2);
  };
  const extra = () => [
    tool().taskId ? "任务 " + tool().taskId : "",
    executionLabel(tool().executionStatus),
    tool().exitCode != null ? "退出码 " + tool().exitCode : "",
  ].filter(Boolean).join("  ·  ");
  return (
    <View style={{
      gap: 7, paddingHorizontal: 11, paddingVertical: 7, borderRadius: 11, borderWidth: 1,
      backgroundColor: failed() ? "#FFF9F7" : rail, borderColor: failed() ? "#F1D6CF" : line,
    }}>
      <View role="button" accessibilityLabel={"工具 " + displayName(tool().name) + " · " + state()}
        class={hover} onPress={() => open.update((value) => !value)}
        style={{ ...row, gap: 8, borderRadius: 6, minHeight: 26 }}>
        <Icon name={symbol(tool().name)} color={failed() ? danger : gray} size={16} />
        <Text style={{ color: ink, fontSize: 13, fontWeight: 600, numberOfLines: 1, maxWidth: "38%" }}>
          {action(tool().name)}
        </Text>
        <Text style={{ fontSize: 12.5, color: gray, flex: 1, numberOfLines: 1, fontFamily: mono }}>
          {summarize(tool()) || tool().title}
        </Text>
        <If when={tool().durationMs != null}>
          <Text style={{ fontSize: 12, color: muted }}>{duration(tool().durationMs)}</Text>
        </If>
        <If when={tool().status === "completed" && !failed()}
          else={<Text style={{ color: failed() ? danger : muted, fontSize: 12 }}>{state()}</Text>}>
          <Icon name="check" color={accent} size={15} />
        </If>
        <Icon name={open() ? "chevron-down" : "chevron-right"} size={15} color={muted} />
      </View>
      <If when={tool().todos?.length && (!p.planVisible || open())}>
        <PlanRows items={tool().todos ?? []} />
      </If>
      <Each of={open() || failed() ? tool().changes ?? [] : []}>
        {(change) => (
          <View style={{ ...row, gap: 9 }}>
            <Text style={{ fontSize: 12.5, color: ink, flex: 1, numberOfLines: open() ? undefined : 1, userSelect: "text" }}>
              {change().path || "变更"}
            </Text>
            <Text style={{ fontSize: 12, color: accent }}>+{change().added}</Text>
            <Text style={{ fontSize: 12, color: danger }}>−{change().removed}</Text>
          </View>
        )}
      </Each>
      <If when={open() && extra()}>
        <Text style={{ color: muted, fontSize: 12, numberOfLines: open() ? undefined : 1, userSelect: "text" }}>{extra()}</Text>
      </If>
      <If when={(open() || failed()) && (tool().images || tool().imagesOmitted)}>
        <Text style={{ fontSize: 12, color: muted }}>
          {"图片 × " + (tool().images ?? 0)}
          {tool().imagesOmitted ? " · 另有 " + tool().imagesOmitted + " 张未展示" : ""}
        </Text>
      </If>
      <If when={open()} else={
        <If when={failed() && tool().output}>
          <Text style={{
            color: danger, fontFamily: mono, fontSize: 12.5, lineHeight: 19,
            userSelect: "text", numberOfLines: 3, paddingBottom: 3,
          }}>{tool().output}</Text>
        </If>
      }>
        <If when={tool().title && tool().title !== tool().name}>
          <Text style={{ color: gray, fontSize: 13, userSelect: "text" }}>{tool().title}</Text>
        </If>
        <Each of={tool().locations ?? []}>
          {(loc) => (
            <Text style={{ color: gray, fontSize: 12, userSelect: "text", fontFamily: mono }}>
              {loc().path + (loc().line == null ? "" : ":" + loc().line)}
            </Text>
          )}
        </Each>
        <If when={substitution(tool())}>
          {(change) => <Replacement before={change().before} after={change().after} />}
        </If>
        <If when={tool().rawInput != null}><Detail title="调用参数" value={input()} /></If>
        <If when={tool().output}><Detail title="执行输出" value={tool().output ?? ""} failed={failed()} /></If>
        <Text style={{ fontSize: 12, color: muted, userSelect: "text" }}>
          {tool().name + "  ·  调用 ID  " + tool().id + (tool().outputRef ? "  ·  输出引用  " + tool().outputRef : "")}
        </Text>
      </If>
      <If when={open() && (tool().inputTruncated || tool().outputTruncated || tool().executionOutputTruncated)}>
        <Text style={{ fontSize: 12, color: muted }}>
          {[tool().inputTruncated ? "参数" : "", tool().outputTruncated || tool().executionOutputTruncated ? "输出" : ""].filter(Boolean).join("、") + "已截断"}
        </Text>
      </If>
    </View>
  );
}
