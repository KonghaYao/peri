//! Story and variant keys shared by the sidebar, CLI and snapshot dumps.
use super::*;

// ---------------------------------------------------------------------------
// Story registry
// ---------------------------------------------------------------------------

const TEXTAREA_VARIANTS: &[Variant] = &[
    Variant {
        key: "placeholder",
        note: "Click the prompt to edit a local draft.",
        initial: textarea_placeholder_initial,
    },
    Variant {
        key: "focused",
        note: "Type a draft. Click to reposition the cursor.",
        initial: textarea_focused_initial,
    },
    Variant {
        key: "cjk",
        note: "Click between wide characters to move the cursor.",
        initial: textarea_cjk_initial,
    },
    Variant {
        key: "wrapped",
        note: "Click a wrapped line to edit the original draft.",
        initial: textarea_wrapped_initial,
    },
    Variant {
        key: "narrow",
        note: "14-column viewport with the same click-to-caret mapping.",
        initial: textarea_narrow_initial,
    },
];

const LIST_VARIANTS: &[Variant] = &[
    Variant {
        key: "first",
        note: "Select a file. Scroll to browse without moving the selection.",
        initial: list_first_initial,
    },
    Variant {
        key: "middle",
        note: "Click as enter; the wheel scrolls the view, not the selection.",
        initial: list_middle_initial,
    },
    Variant {
        key: "last",
        note: "Click as enter at the end; each wheel notch scrolls three rows.",
        initial: list_last_initial,
    },
    Variant {
        key: "plain",
        note: "No header/footer; every content row is clickable.",
        initial: list_plain_initial,
    },
];

const SCROLLBAR_VARIANTS: &[Variant] = &[
    Variant {
        key: "top",
        note: "Drag the thumb or click the track to jump.",
        initial: scrollbar_top_initial,
    },
    Variant {
        key: "middle",
        note: "Wheel changes the position, mirroring ScrollView scrolling.",
        initial: scrollbar_middle_initial,
    },
    Variant {
        key: "bottom",
        note: "Scroll up or drag the thumb to the first row.",
        initial: scrollbar_bottom_initial,
    },
];

const COMPLETION_VARIANTS: &[Variant] = &[
    Variant {
        key: "mention",
        note: "Click a row to select it; @ rows have no description column.",
        initial: completion_mention_initial,
    },
    Variant {
        key: "slash",
        note: "Label and description columns; tier colours are written by the host.",
        initial: completion_slash_initial,
    },
    Variant {
        key: "scrolled",
        note: "Eight-row window; clicks map painted rows back to full-list indexes.",
        initial: completion_scrolled_initial,
    },
    Variant {
        key: "empty",
        note: "No candidates: empty text is painted and no row is clickable.",
        initial: completion_empty_initial,
    },
];

const MERMAID_VARIANTS: &[Variant] = &[
    Variant {
        key: "flowchart",
        note: "官方 CI/CD 流程：三个 subgraph 与判定分支。",
        initial: mermaid::flowchart_initial,
    },
    Variant {
        key: "sequence",
        note: "官方支付流程：autonumber、activate 与 alt 分支。",
        initial: mermaid::sequence_initial,
    },
    Variant {
        key: "state",
        note: "官方基础状态机：起点、终态与转移边。",
        initial: mermaid::state_initial,
    },
    Variant {
        key: "class",
        note: "官方电商类图：属性、方法、组合与依赖。",
        initial: mermaid::class_initial,
    },
    Variant {
        key: "er",
        note: "官方基础 ER 图：四实体、属性与基数关系。",
        initial: mermaid::er_initial,
    },
    Variant {
        key: "pie",
        note: "官方饼图：标题、分片标签与占比。",
        initial: mermaid::pie_initial,
    },
    Variant {
        key: "journey",
        note: "官方用户旅程：分组任务与满意度评分。",
        initial: mermaid::journey_initial,
    },
    Variant {
        key: "gantt",
        note: "官方甘特图：日期轴、分组任务与持续时长。",
        initial: mermaid::gantt_initial,
    },
    Variant {
        key: "timeline",
        note: "官方时间线：时间段与多事件。",
        initial: mermaid::timeline_initial,
    },
    Variant {
        key: "gitgraph",
        note: "官方 Git 图：分支、合并与 tag。",
        initial: mermaid::gitgraph_initial,
    },
    Variant {
        key: "mindmap",
        note: "官方思维导图：根节点与多层子树。",
        initial: mermaid::mindmap_initial,
    },
    Variant {
        key: "quadrant",
        note: "官方象限图：坐标轴、四个象限与散点。",
        initial: mermaid::quadrant_initial,
    },
    Variant {
        key: "requirement",
        note: "官方需求图：六类需求、元素与全部关系。",
        initial: mermaid::requirement_initial,
    },
    Variant {
        key: "sankey",
        note: "官方桑基图：来源、去向与流量宽度。",
        initial: mermaid::sankey_initial,
    },
    Variant {
        key: "xychart",
        note: "官方 XY 图：柱状与折线叠加。",
        initial: mermaid::xychart_initial,
    },
    Variant {
        key: "architecture",
        note: "官方架构图：分组、服务与连线。",
        initial: mermaid::architecture_initial,
    },
    Variant {
        key: "packet",
        note: "官方报文图：位区间与字段标签。",
        initial: mermaid::packet_initial,
    },
    Variant {
        key: "streaming",
        note: "拖动进度条或自动播放；只把已确认的语句绘成字符图。",
        initial: mermaid::streaming_initial,
    },
];

/// Chart variants are generated from the gallery's demo table so keys and
/// notes keep a single source of truth.
macro_rules! chart_variants {
    ($($demo:literal => $initial:ident),+ $(,)?) => {
        $(fn $initial() -> StoryState {
            StoryState::Chart { demo: $demo }
        })+

        pub(crate) const CHART_VARIANTS: &[Variant] = &[
            $(Variant {
                key: crate::charts::DEMOS[$demo].key,
                note: crate::charts::DEMOS[$demo].note,
                initial: $initial,
            }),+
        ];
    };
}

chart_variants!(
    0 => chart_bars,
    1 => chart_boxplot,
    2 => chart_bubble,
    3 => chart_bullet,
    4 => chart_calendar,
    5 => chart_candlestick,
    6 => chart_chartstack,
    7 => chart_depth,
    8 => chart_funnel,
    9 => chart_gantt,
    10 => chart_gauge,
    11 => chart_heatmap,
    12 => chart_histogram,
    13 => chart_line,
    14 => chart_lollipop,
    15 => chart_paired_bars,
    16 => chart_pie,
    17 => chart_radar,
    18 => chart_radial,
    19 => chart_renko,
    20 => chart_rose,
    21 => chart_sankey,
    22 => chart_slope,
    23 => chart_sparkline,
    24 => chart_stacked_area,
    25 => chart_stream,
    26 => chart_treemap,
    27 => chart_violin,
    28 => chart_waterfall,
    29 => chart_instruments,
    30 => chart_cyber,
    31 => chart_themes,
    32 => chart_showcase,
    33 => chart_interactive,
    34 => chart_bench,
);

pub(crate) const STORIES: &[Story] = &[
    Story {
        key: "textarea",
        title: "TextArea",
        variants: TEXTAREA_VARIANTS,
    },
    Story {
        key: "list",
        title: "List",
        variants: LIST_VARIANTS,
    },
    Story {
        key: "scrollbar",
        title: "Scrollbar",
        variants: SCROLLBAR_VARIANTS,
    },
    Story {
        key: "completion",
        title: "Completion",
        variants: COMPLETION_VARIANTS,
    },
    Story {
        key: "activity",
        title: "Tool activity",
        variants: activity::VARIANTS,
    },
    Story {
        key: "review",
        title: "Code review",
        variants: review::VARIANTS,
    },
    Story {
        key: "form",
        title: "Provider form",
        variants: form::VARIANTS,
    },
    Story {
        key: "markdown",
        title: "Markdown",
        variants: MARKDOWN_VARIANTS,
    },
    Story {
        key: "openui",
        title: "OpenUI",
        variants: openui::VARIANTS,
    },
    Story {
        key: "mermaid",
        title: "Mermaid",
        variants: MERMAID_VARIANTS,
    },
    Story {
        key: "mermaid-compare",
        title: "Mermaid · limu",
        variants: mermaid_compare::VARIANTS,
    },
    Story {
        key: "mermaid-matrix",
        title: "Mermaid · Matrix",
        variants: mermaid_matrix::LIMU_VARIANTS,
    },
    Story {
        key: "mermaid-unsupported",
        title: "Mermaid · Unsupported",
        variants: mermaid_matrix::UNSUPPORTED_VARIANTS,
    },
    Story {
        key: "overlay",
        title: "Overlay",
        variants: overlay::VARIANTS,
    },
    Story {
        key: "spinner",
        title: "Spinner",
        variants: spinner::VARIANTS,
    },
    Story {
        key: "image",
        title: "Image",
        variants: image::VARIANTS,
    },
    Story {
        key: "charts",
        title: "tui-chart",
        variants: CHART_VARIANTS,
    },
];
