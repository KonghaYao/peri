//! OpenUI examples rendered through the same document path as Markdown.
use super::{StoryState, Variant, document_state, streaming};

const OPENUI_STACK_COLUMN: &str = r#"```gen-ui
root = Stack([
  Text("第一行：column 布局"),
  Text("第二行：子组件按顺序堆叠"),
  Text("第三行：宽度自适应")
], "column")
```
"#;

const OPENUI_STACK_ROW: &str = r#"```gen-ui
root = Stack([
  Text("左"),
  Text("中"),
  Text("右")
], "row")
```
"#;

const OPENUI_CARD: &str = r#"```gen-ui
root = Card([
  Heading("任务概览", 2),
  Text("Card 以边框包裹子组件", "muted"),
  Divider(),
  Text("边框占用宽度时会自动降级")
], "卡片标题")
```
"#;

const OPENUI_TEXT: &str = r#"```gen-ui
root = Stack([
  Text("默认正文 Text"),
  Text("弱化文本", "muted"),
  Text("标题语义", "heading"),
  Text("等宽代码语义", "code")
], "column")
```
"#;

const OPENUI_HEADING: &str = r#"```gen-ui
root = Stack([
  Heading("一级标题", 1),
  Heading("二级标题", 2),
  Heading("三级标题", 3)
], "column")
```
"#;

const OPENUI_LIST: &str = r#"```gen-ui
root = Stack([
  List(["无序甲", "无序乙"]),
  List(["第一步", "第二步", "第三步"], true)
], "column")
```
"#;

const OPENUI_TABLE: &str = r#"```gen-ui
root = Table(["名称", "状态"], [["Markdown", "完成"], ["OpenUI", "完成"], ["Storybook", "交互"]], "组件矩阵")
```
"#;

const OPENUI_KEY_VALUE: &str = r#"```gen-ui
root = KeyValue([{key: "语言", value: "Rust"}, {key: "渲染", value: "ratatui"}, {key: "宽度", value: 80}], "详情")
```
"#;

const OPENUI_PROGRESS: &str = r#"```gen-ui
root = Stack([
  Progress("解析", 70, 100),
  Progress("渲染", 40, 100),
  Progress("完成", 100, 100)
], "column")
```
"#;

const OPENUI_DIVIDER: &str = r#"```gen-ui
root = Stack([
  Text("分段一"),
  Divider(),
  Text("分段二")
], "column")
```
"#;

const OPENUI_BUTTON: &str = r#"```gen-ui
root = Stack([
  Button("继续", @ToAssistant("继续处理"), "primary"),
  Button("查看文档", @OpenUrl("https://example.com"), "secondary")
], "column")
```
"#;

const OPENUI_BAR_CHART: &str = r#"```gen-ui
root = BarChart([{label: "Markdown", value: 42}, {label: "OpenUI", value: 28}, {label: "交互", value: 15}], "每周渲染")
```
"#;

const OPENUI_SPARKLINE: &str = r#"```gen-ui
root = Sparkline([1, 3, 2, 5, 4, 7, 6, 9, 8, 11], "延迟抖动")
```
"#;

const RELEASE: &str = r#"**暂缓上线。** 峰值内存超过 320 MiB 上限。

```gen-ui
root = Stack([
  Changes([
    {label: "冷启动", before: "940 ms", after: "620 ms"},
    {label: "p95 延迟", before: "156 ms", after: "103 ms"},
    {label: "峰值内存", before: "312 MiB", after: "338 MiB"}
  ], "同机回放 · 200 次请求"),
  Callout("上线前", "排查新增分配，再用同一批请求复测。", "warning")
])
```
"#;

const CHECKS: &str = r#"两个用例失败，尚未验证其余 12 项。

```gen-ui
root = Stack([
  Progress("回归用例", 36, 48),
  Table(["失败用例", "观察结果"], [["resume_after_resize", "阅读位置偏移"], ["copy_cjk", "末尾少一个汉字"]]),
  Button("复查失败用例", @ToAssistant("请复查这两个失败用例。"))
])
```
"#;

fn openui_stack_column_initial() -> StoryState {
    document_state(OPENUI_STACK_COLUMN, 0)
}

fn openui_stack_row_initial() -> StoryState {
    document_state(OPENUI_STACK_ROW, 0)
}

fn openui_card_initial() -> StoryState {
    document_state(OPENUI_CARD, 0)
}

fn openui_text_initial() -> StoryState {
    document_state(OPENUI_TEXT, 0)
}

fn openui_heading_initial() -> StoryState {
    document_state(OPENUI_HEADING, 0)
}

fn openui_list_initial() -> StoryState {
    document_state(OPENUI_LIST, 0)
}

fn openui_table_initial() -> StoryState {
    document_state(OPENUI_TABLE, 0)
}

fn openui_key_value_initial() -> StoryState {
    document_state(OPENUI_KEY_VALUE, 0)
}

fn openui_progress_initial() -> StoryState {
    document_state(OPENUI_PROGRESS, 0)
}

fn openui_divider_initial() -> StoryState {
    document_state(OPENUI_DIVIDER, 0)
}

fn openui_button_initial() -> StoryState {
    document_state(OPENUI_BUTTON, 0)
}

fn openui_bar_chart_initial() -> StoryState {
    document_state(OPENUI_BAR_CHART, 0)
}

fn openui_sparkline_initial() -> StoryState {
    document_state(OPENUI_SPARKLINE, 0)
}

pub(super) const VARIANTS: &[Variant] = &[
    Variant {
        key: "stack-column",
        note: "Stack(column) stacks children vertically with block spacing.",
        initial: openui_stack_column_initial,
    },
    Variant {
        key: "stack-row",
        note: "Stack(row) places children side by side when width allows.",
        initial: openui_stack_row_initial,
    },
    Variant {
        key: "card",
        note: "Card frames children with a titled border and inner padding.",
        initial: openui_card_initial,
    },
    Variant {
        key: "text",
        note: "Text variants: body, muted, heading and code.",
        initial: openui_text_initial,
    },
    Variant {
        key: "heading",
        note: "Heading levels 1-3 use accent styling and bold fallbacks.",
        initial: openui_heading_initial,
    },
    Variant {
        key: "list",
        note: "List renders bullets and ordered numbering.",
        initial: openui_list_initial,
    },
    Variant {
        key: "table",
        note: "Table switches from a grid to labeled records in tight spaces.",
        initial: openui_table_initial,
    },
    Variant {
        key: "key-value",
        note: "KeyValue prints `key: value` rows under an optional title.",
        initial: openui_key_value_initial,
    },
    Variant {
        key: "progress",
        note: "Progress keeps the fraction and drops the track on narrow screens.",
        initial: openui_progress_initial,
    },
    Variant {
        key: "divider",
        note: "Divider spans the available width with a dim rule.",
        initial: openui_divider_initial,
    },
    Variant {
        key: "button",
        note: "Buttons keep their action descriptors while rendering labels.",
        initial: openui_button_initial,
    },
    Variant {
        key: "bar-chart",
        note: "BarChart renders with tui-chart horizontal bars (axis + values).",
        initial: openui_bar_chart_initial,
    },
    Variant {
        key: "sparkline",
        note: "Sparkline renders with tui-chart glyphs beside the value.",
        initial: openui_sparkline_initial,
    },
    Variant {
        key: "streaming",
        note: "逐字符到达的 GenUI 围栏：闭合前按文本降级，闭合后渲染组件。",
        initial: streaming::openui_streaming_initial,
    },
    Variant {
        key: "release",
        note: "Before and after values share one scale of comparison. Resize to stack them.",
        initial: || document_state(RELEASE, 0),
    },
    Variant {
        key: "checks",
        note: "An exact count, failing checks and a follow-up draft. Preview only.",
        initial: || document_state(CHECKS, 0),
    },
];
