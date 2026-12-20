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

const CHECKS: &str = r#"34 项通过，2 项失败，12 项待跑。

```gen-ui
root = Stack([
  Progress("回归执行进度", 36, 48),
  Callout("回归风险", "可能丢失阅读位置，或在复制时漏掉末尾汉字。", "warning"),
  Button($more ? "收起失败明细" : "展开失败明细", @Set($more, !$more)),
  $more ? KeyValue([{key: "resize", value: "可能丢失阅读位置"}, {key: "copy", value: "可能漏掉末尾汉字"}]) : null
])
$more = false
```
"#;

const NATIVE_TABLE: &str = r#"| 方案 | p95（ms） | 峰值内存（MiB） |
| --- | ---: | ---: |
| 基线 | 156 | 312 |
| 缓存 | 103 | 338 |
"#;

const TIMELINE: &str = r#"CI 总耗时 **27 秒**。

```gen-ui
root = Timeline([
  {label: "编译", start: 0, end: 12},
  {label: "静态检查", start: 4, end: 9},
  {label: "测试", start: 12, end: 24},
  {label: "打包", start: 20, end: 27}
], "CI 时间线（0–27 秒）")
```
"#;

const HEATMAP: &str = r#"今天 15 点的重试最集中，三个服务共 17 次，其中网关占 12 次，是最大的热点。

```gen-ui
root = Heatmap(["09:00", "12:00", "15:00", "18:00"], [
  {label: "网关", values: [0, 3, 12, 2]},
  {label: "搜索", values: [1, 7, 4, 0]},
  {label: "支付", values: [0, 2, 1, 5]}
], "今天 09–18 点重试次数")
```
"#;

const TRENDS: &str = r#"新版 p95 从周一到周日持续下降，旧版则上下波动。到周日，新版比旧版低 45 毫秒。

```gen-ui
root = Trends([
  {label: "旧版", values: [160, 152, 167, 154, 149, 151, 153]},
  {label: "新版", values: [159, 143, 122, 117, 115, 109, 108]}
], "周一至周日 p95（毫秒）")
```
"#;

const ENVIRONMENTS: &str = r#"### 各环境的使用限制

```gen-ui
root = Stack([
  Card([KeyValue([
    {key: "环境", value: "本地沙盒"},
    {key: "审批", value: "无需审批"},
    {key: "操作", value: "可重置"}
  ])], "dev"),
  Card([KeyValue([
    {key: "环境", value: "线上环境"},
    {key: "审批", value: "必须人工审批"},
    {key: "操作", value: "只读"}
  ])], "prod")
], "row")
```
"#;

const DETAILS: &str = r#"迁移检查已完成，仍需人工决定是否发布。

```gen-ui
root = Card([
  Heading("发布准备"),
  Text("只读检查 · 预发布环境", "muted"),
  Divider(),
  $more ? List(["确认维护窗口", "确认回滚负责人"], true) : null,
  $more ? Button("收起清单", @Reset($more)) : Button("查看清单", @Set($more, true)),
  Button("起草复查问题", @ToAssistant("请说明回滚前还需要复查哪些条件。"))
], "迁移")
$more = false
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
        note: "Legacy Table uses Markdown grid sizing and word wrapping.",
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
        note: "先画已完成的行，等到进度参数闭合再显示分数。",
        initial: streaming::openui_streaming_initial,
    },
    Variant {
        key: "release",
        note: "Before and after values share one scale of comparison. Resize to stack them.",
        initial: || document_state(RELEASE, 0),
    },
    Variant {
        key: "checks",
        note: "Keep risk visible before revealing optional detail. Preview only.",
        initial: || document_state(CHECKS, 0),
    },
    Variant {
        key: "native-table",
        note: "Use Markdown for exact comparisons, including on a narrow screen.",
        initial: || document_state(NATIVE_TABLE, 0),
    },
    Variant {
        key: "timeline",
        note: "Aligned intervals expose parallel work and preserve exact endpoints.",
        initial: || document_state(TIMELINE, 0),
    },
    Variant {
        key: "heatmap",
        note: "Use both density and values to locate hotspots, even without color.",
        initial: || document_state(HEATMAP, 0),
    },
    Variant {
        key: "trends",
        note: "Two series share a scale and show their exact final samples.",
        initial: || document_state(TRENDS, 0),
    },
    Variant {
        key: "environments",
        note: "Independent summaries share a row when each card has room.",
        initial: || document_state(ENVIRONMENTS, 0),
    },
    Variant {
        key: "details",
        note: "Local details and an editable follow-up. Storybook previews the initial state.",
        initial: || document_state(DETAILS, 0),
    },
];
