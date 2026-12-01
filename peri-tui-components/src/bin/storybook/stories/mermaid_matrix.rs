//! limu 全图型矩阵：25 类可画图型的两档固定列宽目检页，以及 8 类被拒绝图型的
//! 「为什么不行」页。
//!
//! 25 类统一走消息区的内联入口 —— [`stream::detect_mode`] 识图后交给
//! [`engine::render_inline_with`] 并显式指定 limu 后端，因此共享消息区的概览
//! 门控与 21 行裁剪口径；80/40 两档同时渲染，实际行数、列数与裁剪总数直接写在
//! 页面上。显式后端也保证人工目检不受进程级 `PERI_MERMAID_ENGINE*` 影响。
//!
//! 8 类被 limu-ascii 的 `UNSUPPORTED` 能力表拒绝（0.2.1 固定为 gantt/gitGraph/
//! packet/pie/radar/sankey/treeView/xychart）：pie/gantt/xychart/gitGraph/
//! sankey/packet 在 Peri 里按图型回退 mermaid-text，这里展示该后端的真实输出；
//! radar/treeView 没有 Peri 识图映射，是 [`DiagramMode::SourceOnly`]，只展示源码。
//! 页面不生成任何 limu 输出，原因行由 limu-ascii 的 [`limu_ascii::Unsupported`]
//! 展示文本与 `supports()` 能力表推导。

use peri_tui_components::mermaid::engine::{self, RenderEngine};
use peri_tui_components::mermaid::stream::{self, DiagramMode};
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use super::document::DocumentContent;
use super::{StoryState, accent_style, muted_style, normal_style};

/// 两档固定排版宽度；与终端宽度无关，便于同一屏逐类核对。
pub(super) const LIMU_WIDTHS: [usize; 2] = [80, 40];

/// 图型在 Storybook 中的落点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatrixRoute {
    /// limu-ascii 可画：显式 limu 后端的两档输出。
    Limu,
    /// limu-ascii 拒绝，Peri 按图型回退 mermaid-text。
    MermaidTextFallback { diagram: &'static str },
    /// limu-ascii 拒绝且 Peri 无识图映射：消息区只展示源码。
    SourceOnly { diagram: &'static str },
}

/// 一条矩阵页面的静态元数据；源码另由 [`DocumentContent::MermaidMatrix`] 持有。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MatrixMeta {
    /// Storybook 变体键与页面标题。
    pub(crate) kind: &'static str,
    /// 仓库内样图路径（相对 `mermaid/`）。
    pub(crate) sample: &'static str,
    /// 图型在 Peri 与 limu-ascii 中的实际落点。
    pub(crate) route: MatrixRoute,
}

fn matrix_story(source: &'static str, meta: MatrixMeta) -> StoryState {
    StoryState::Document {
        content: DocumentContent::MermaidMatrix { source, meta },
        scroll: 0,
        h_scroll: 0,
        pressed_button: None,
        h_drag: None,
        layout: None,
    }
}

macro_rules! limu_variants {
    ($( $initial:ident => $key:literal, $stem:literal, $note:literal ),+ $(,)?) => {
        $(fn $initial() -> StoryState {
            matrix_story(
                include_str!(concat!("../../../mermaid/testdata/", $stem, ".mmd")),
                MatrixMeta {
                    kind: $key,
                    sample: concat!("testdata/", $stem, ".mmd"),
                    route: MatrixRoute::Limu,
                },
            )
        })+

        pub(super) const LIMU_VARIANTS: &[super::Variant] = &[
            $(super::Variant {
                key: $key,
                note: $note,
                initial: $initial,
            }),+
        ];
    };
}

limu_variants!(
    limu_flowchart => "flowchart", "flowchart", "flowchart LR：判定分支、子图与边标签。",
    limu_sequence => "sequence", "sequence", "时序图：autonumber、activate 与 alt 分支。",
    limu_block => "block", "block_nested_anonymous", "block：嵌套分组共享框线（已知限制）。",
    limu_state => "state", "state", "状态机：复合状态与迁移标签。",
    limu_class => "class", "class", "类图：字段、方法与关系。",
    limu_er => "er", "er", "ER 图：实体、属性与基数。",
    limu_mindmap => "mindmap", "mindmap", "思维导图：多层分支。",
    limu_architecture => "architecture", "architecture", "架构图：服务分组与跨组连线。",
    limu_journey => "journey", "journey", "用户旅程：阶段、任务与心情分值。",
    limu_timeline => "timeline", "timeline", "时间线：年代与事件。",
    limu_quadrant => "quadrant", "quadrant", "象限图：四象限散点。",
    limu_requirement => "requirement", "requirement", "需求图：元素、属性与关系（71 行，内联裁剪）。",
    limu_kanban => "kanban", "kanban", "看板：列与卡片。",
    limu_c4 => "c4", "c4", "C4Context：人物、系统与关系。",
    limu_agentflow => "agentflow", "agentflow", "agentflow-beta：开始/结束节点。",
    limu_cynefin => "cynefin", "cynefin", "cynefin-beta：四域与转移动线。",
    limu_eventmodeling => "eventmodeling", "eventmodeling", "eventmodeling：命令、事件与读模型。",
    limu_info => "info", "info", "info：版本信息单行输出。",
    limu_ishikawa => "ishikawa", "ishikawa", "鱼骨图：类别与原因。",
    limu_railroad => "railroad", "railroad", "铁路图：EBNF 序列与可选项。",
    limu_swimlane => "swimlane", "swimlane", "泳道图：跨角色流程。",
    limu_treemap => "treemap", "treemap", "矩形树图：面积按数值。",
    limu_usecase => "usecase", "usecase", "用例图：参与者与用例。",
    limu_venn => "venn", "venn", "维恩图：集合与交集。",
    limu_wardley => "wardley", "wardley", "Wardley 地图：演进与可见性。",
);

macro_rules! unsupported_variants {
    ($( $initial:ident => ($key:literal, $stem:literal, $diagram:literal, $route:ident, $note:literal) ),+ $(,)?) => {
        $(fn $initial() -> StoryState {
            matrix_story(
                include_str!(concat!("../../../mermaid/testdata/", $stem, ".mmd")),
                MatrixMeta {
                    kind: $key,
                    sample: concat!("testdata/", $stem, ".mmd"),
                    route: MatrixRoute::$route { diagram: $diagram },
                },
            )
        })+

        pub(super) const UNSUPPORTED_VARIANTS: &[super::Variant] = &[
            $(super::Variant {
                key: $key,
                note: $note,
                initial: $initial,
            }),+
        ];
    };
}

unsupported_variants!(
    unsupported_pie => ("pie", "pie", "pie", MermaidTextFallback, "饼图按面积表意，字符格会误导；Peri 回退 mermaid-text。"),
    unsupported_gantt => ("gantt", "gantt", "gantt", MermaidTextFallback, "甘特图按时间条表意；Peri 回退 mermaid-text。"),
    unsupported_xychart => ("xychart", "xychart", "xychart", MermaidTextFallback, "柱线图按高度表意；Peri 回退 mermaid-text。"),
    unsupported_gitgraph => ("gitGraph", "gitgraph", "gitGraph", MermaidTextFallback, "分支线在字符格中不可辨；Peri 回退 mermaid-text。"),
    unsupported_sankey => ("sankey", "sankey", "sankey", MermaidTextFallback, "桑基图按流宽表意；Peri 回退 mermaid-text。"),
    unsupported_packet => ("packet", "packet", "packet", MermaidTextFallback, "报文图按位域宽度表意；Peri 回退 mermaid-text。"),
    unsupported_radar => ("radar", "radar", "radar", SourceOnly, "limu-ascii 拒绝雷达图；Peri 只展示源码（SourceOnly）。"),
    unsupported_treeview => ("treeView", "treeview", "treeView", SourceOnly, "limu-ascii 拒绝 treeView；Peri 只展示源码（SourceOnly）。"),
);

/// 文档行：按元数据选择两档 limu 输出、mermaid-text 回退或源码页。
pub(crate) fn lines(source: &str, meta: MatrixMeta, _terminal_width: usize) -> Vec<Line<'static>> {
    match meta.route {
        MatrixRoute::Limu => limu_page(source, meta),
        MatrixRoute::MermaidTextFallback { diagram } => fallback_page(source, meta, diagram),
        MatrixRoute::SourceOnly { diagram } => source_only_page(source, meta, diagram),
    }
}

/// 一档内联渲染结果；字段来自引擎返回值，故事页与测试共用。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Section {
    requested_width: usize,
    engine: RenderEngine,
    lines: Vec<String>,
    cols: usize,
    clipped: Option<usize>,
}

/// 走引擎内联入口（显式后端），保留概览/裁剪元数据与真实生产者。
fn inline_section(
    engine: RenderEngine,
    source: &str,
    mode: DiagramMode,
    width: usize,
) -> Result<Section, String> {
    let output = engine::render_inline_with(engine, source, mode, width)
        .map_err(|error| error.reason().to_owned())?;
    let lines = output.lines().to_vec();
    let cols = columns(&lines);
    Ok(Section {
        requested_width: width,
        engine: output.engine(),
        lines,
        cols,
        clipped: output.clipped(),
    })
}

fn columns(lines: &[String]) -> usize {
    lines
        .iter()
        .map(|line| UnicodeWidthStr::width(line.trim_end()))
        .max()
        .unwrap_or(0)
}

fn title_line(meta: MatrixMeta, capability: &str, source: &str) -> Line<'static> {
    Line::styled(
        format!(
            "{} · {} · 样图 {}（源码 {} 行）",
            meta.kind,
            capability,
            meta.sample,
            source.lines().count(),
        ),
        accent_style(),
    )
}

fn limu_page(source: &str, meta: MatrixMeta) -> Vec<Line<'static>> {
    let mode = stream::detect_mode(source, true);
    let mut rows = vec![
        title_line(meta, "limu 可画", source),
        Line::styled(
            format!(
                "识图：{mode:?} · 后端：limu（显式）· 固定档：{} / {} 列",
                LIMU_WIDTHS[0], LIMU_WIDTHS[1]
            ),
            muted_style(),
        ),
    ];
    for width in LIMU_WIDTHS {
        rows.push(Line::styled(
            format!("── limu @ {width} 列 ──"),
            accent_style(),
        ));
        rows.extend(section_rows(
            inline_section(RenderEngine::Limu, source, mode, width),
            source,
        ));
    }
    rows
}

fn fallback_page(source: &str, meta: MatrixMeta, diagram: &'static str) -> Vec<Line<'static>> {
    let mode = stream::detect_mode(source, true);
    let mut rows = vec![
        title_line(meta, "limu-ascii 拒绝", source),
        Line::styled(format!("原因：{}", refusal_reason(diagram)), accent_style()),
        Line::styled(
            format!(
                "上游能力表：limu_ascii::supports({diagram:?}) = {}",
                limu_ascii::supports(diagram)
            ),
            muted_style(),
        ),
        Line::styled(
            format!("Peri 路径：limu_backend::supported({mode:?}) = false"),
            muted_style(),
        ),
        Line::styled("后端：mermaid-text（按图型回退）", muted_style()),
    ];
    for width in LIMU_WIDTHS {
        rows.push(Line::styled(
            format!("── mermaid-text @ {width} 列（真实回退结果）──"),
            accent_style(),
        ));
        rows.extend(section_rows(
            inline_section(RenderEngine::MermaidText, source, mode, width),
            source,
        ));
    }
    rows
}

fn source_only_page(source: &str, meta: MatrixMeta, diagram: &'static str) -> Vec<Line<'static>> {
    let mode = stream::detect_mode(source, true);
    let mut rows = vec![
        title_line(meta, "limu-ascii 拒绝", source),
        Line::styled(format!("原因：{}", refusal_reason(diagram)), accent_style()),
        Line::styled(
            format!(
                "上游能力表：limu_ascii::supports({diagram:?}) = {}",
                limu_ascii::supports(diagram)
            ),
            muted_style(),
        ),
        Line::styled(
            format!("Peri 路径：stream::detect_mode = {mode:?}"),
            muted_style(),
        ),
        Line::styled(
            "后端：源码视图（不进入 limu / mermaid-text 排版）",
            muted_style(),
        ),
        Line::styled("── 源码（SourceOnly 不绘制）──", accent_style()),
    ];
    rows.extend(
        source
            .lines()
            .map(|line| Line::styled(line.to_owned(), muted_style())),
    );
    rows
}

/// limu-ascii 0.2.1 拒绝某图型时的展示文本；`supports()` 以同一 `diagram` 名判表。
fn refusal_reason(diagram: &str) -> String {
    limu_ascii::Unsupported {
        diagram: diagram.to_owned(),
    }
    .to_string()
}

fn section_rows(section: Result<Section, String>, source: &str) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    match section {
        Ok(section) => {
            let overflow = section.cols.saturating_sub(section.requested_width);
            let suffix = if overflow > 0 {
                format!(" · 超出请求列宽 {overflow}，需横滚")
            } else {
                String::new()
            };
            rows.push(Line::styled(
                format!(
                    "结果：{} 行 × {} 列 · {}{suffix}",
                    section.lines.len(),
                    section.cols,
                    section.engine.label()
                ),
                muted_style(),
            ));
            rows.extend(
                section
                    .lines
                    .into_iter()
                    .map(|line| Line::styled(line, normal_style())),
            );
            if let Some(total) = section.clipped {
                rows.push(Line::styled(
                    format!("已截断：共 {total} 行"),
                    accent_style(),
                ));
            }
        }
        Err(reason) => {
            // 上游限制导致的真实失败保留在页面上，不改成假输出。
            rows.push(Line::styled(format!("渲染失败：{reason}"), accent_style()));
            rows.extend(
                source
                    .lines()
                    .map(|line| Line::styled(line.to_owned(), muted_style())),
            );
        }
    }
    rows.push(Line::default());
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stories::{DocumentContent, STORIES, StoryState};
    use peri_tui_components::mermaid::limu_backend;

    const EXPECTED_LIMU: &[(&str, DiagramMode)] = &[
        ("flowchart", DiagramMode::Flowchart),
        ("sequence", DiagramMode::Sequence),
        ("block", DiagramMode::Block),
        ("state", DiagramMode::State),
        ("class", DiagramMode::Class),
        ("er", DiagramMode::Er),
        ("mindmap", DiagramMode::Mindmap),
        ("architecture", DiagramMode::Architecture),
        ("journey", DiagramMode::Journey),
        ("timeline", DiagramMode::Timeline),
        ("quadrant", DiagramMode::Quadrant),
        ("requirement", DiagramMode::Requirement),
        ("kanban", DiagramMode::Kanban),
        ("c4", DiagramMode::C4),
        ("agentflow", DiagramMode::AgentFlow),
        ("cynefin", DiagramMode::Cynefin),
        ("eventmodeling", DiagramMode::EventModeling),
        ("info", DiagramMode::Info),
        ("ishikawa", DiagramMode::Ishikawa),
        ("railroad", DiagramMode::Railroad),
        ("swimlane", DiagramMode::Swimlane),
        ("treemap", DiagramMode::Treemap),
        ("usecase", DiagramMode::UseCase),
        ("venn", DiagramMode::Venn),
        ("wardley", DiagramMode::Wardley),
    ];

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ExpectedRoute {
        Fallback,
        SourceOnly,
    }

    const EXPECTED_UNSUPPORTED: &[(&str, DiagramMode, &str, ExpectedRoute)] = &[
        ("pie", DiagramMode::Pie, "pie", ExpectedRoute::Fallback),
        (
            "gantt",
            DiagramMode::Gantt,
            "gantt",
            ExpectedRoute::Fallback,
        ),
        (
            "xychart",
            DiagramMode::XyChart,
            "xychart",
            ExpectedRoute::Fallback,
        ),
        (
            "gitGraph",
            DiagramMode::GitGraph,
            "gitGraph",
            ExpectedRoute::Fallback,
        ),
        (
            "sankey",
            DiagramMode::Sankey,
            "sankey",
            ExpectedRoute::Fallback,
        ),
        (
            "packet",
            DiagramMode::Packet,
            "packet",
            ExpectedRoute::Fallback,
        ),
        (
            "radar",
            DiagramMode::SourceOnly,
            "radar",
            ExpectedRoute::SourceOnly,
        ),
        (
            "treeView",
            DiagramMode::SourceOnly,
            "treeView",
            ExpectedRoute::SourceOnly,
        ),
    ];

    fn story(key: &str) -> &'static crate::stories::Story {
        STORIES
            .iter()
            .find(|story| story.key == key)
            .expect("矩阵 story 已注册")
    }

    fn matrix_content(initial: fn() -> StoryState) -> (&'static str, MatrixMeta) {
        match initial() {
            StoryState::Document {
                content: DocumentContent::MermaidMatrix { source, meta },
                ..
            } => (source, meta),
            _ => panic!("矩阵变体必须是 MermaidMatrix 文档"),
        }
    }

    fn variant<'a>(story: &'a crate::stories::Story, key: &str) -> &'a crate::stories::Variant {
        story
            .variants
            .iter()
            .find(|variant| variant.key == key)
            .unwrap_or_else(|| panic!("缺少 {key} 变体"))
    }

    fn page_text(source: &str, meta: MatrixMeta) -> String {
        lines(source, meta, 100)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn limu_matrix_registers_every_drawable_diagram() {
        assert_eq!(LIMU_WIDTHS, [80, 40], "两档固定列宽");
        let story = story("mermaid-matrix");
        assert_eq!(story.variants.len(), EXPECTED_LIMU.len(), "25 类可画图型");
        let mut actual: Vec<&str> = story.variants.iter().map(|variant| variant.key).collect();
        actual.sort_unstable();
        let mut expected: Vec<&str> = EXPECTED_LIMU.iter().map(|(key, _)| *key).collect();
        expected.sort_unstable();
        assert_eq!(actual, expected, "矩阵键必须与可画能力表一一对应");
    }

    #[test]
    fn limu_matrix_renders_through_limu_at_both_widths() {
        let story = story("mermaid-matrix");
        let mut sections = 0;
        for (key, expected_mode) in EXPECTED_LIMU {
            let (source, meta) = matrix_content(variant(story, key).initial);
            assert_eq!(meta.route, MatrixRoute::Limu, "{key} 必须走 limu 页");
            assert_eq!(meta.kind, *key);
            let mode = stream::detect_mode(source, true);
            assert_eq!(mode, *expected_mode, "{key} 识图错误");
            assert!(limu_backend::supported(mode), "{key} 不在 limu 能力表");
            let mut expected_results = Vec::new();
            for width in LIMU_WIDTHS {
                let section = inline_section(RenderEngine::Limu, source, mode, width)
                    .unwrap_or_else(|error| panic!("{key} @ {width} 列渲染失败：{error}"));
                assert_eq!(section.requested_width, width, "{key} 请求列宽");
                assert_eq!(
                    section.engine,
                    RenderEngine::Limu,
                    "{key} @ {width} 列走了错误后端"
                );
                assert!(!section.lines.is_empty(), "{key} @ {width} 列输出为空");
                assert!(section.cols > 0, "{key} @ {width} 列输出无宽度");
                if let Some(total) = section.clipped {
                    assert_eq!(section.lines.len(), 20, "{key} 裁剪后保留 20 行");
                    assert!(total > 20, "{key} 裁剪总数应大于预算");
                }
                expected_results.push(format!(
                    "结果：{} 行 × {} 列",
                    section.lines.len(),
                    section.cols
                ));
                sections += 1;
            }
            let page = page_text(source, meta);
            for width in LIMU_WIDTHS {
                assert!(
                    page.contains(&format!("limu @ {width} 列")),
                    "{key} 页面缺少 {width} 列段"
                );
            }
            for expected in expected_results {
                assert!(
                    page.contains(&expected),
                    "{key} 页面未展示实际行列数 {expected:?}"
                );
            }
            assert!(page.contains("· limu"), "{key} 页面缺少 limu 结果标记");
            assert!(
                !page.contains("· mermaid-text"),
                "{key} 页面混入了 mermaid-text 结果"
            );
        }
        assert_eq!(sections, 50, "25 类 × 80/40 两档");
    }

    #[test]
    fn unsupported_matrix_registers_every_refused_diagram() {
        let story = story("mermaid-unsupported");
        assert_eq!(
            story.variants.len(),
            EXPECTED_UNSUPPORTED.len(),
            "8 类拒绝图型"
        );
        let mut actual: Vec<&str> = story.variants.iter().map(|variant| variant.key).collect();
        actual.sort_unstable();
        let mut expected: Vec<&str> = EXPECTED_UNSUPPORTED.iter().map(|(key, ..)| *key).collect();
        expected.sort_unstable();
        assert_eq!(actual, expected, "拒绝页键必须与能力表一一对应");
    }

    #[test]
    fn unsupported_matrix_shows_real_fallback_or_reason_page() {
        let story = story("mermaid-unsupported");
        for (key, expected_mode, diagram, expected_route) in EXPECTED_UNSUPPORTED {
            let (source, meta) = matrix_content(variant(story, key).initial);
            assert_eq!(meta.kind, *key);
            let mode = stream::detect_mode(source, true);
            assert_eq!(mode, *expected_mode, "{key} 识图错误");
            assert!(
                !limu_backend::supported(mode),
                "{key} 不应出现在 limu 能力表"
            );
            assert!(!limu_ascii::supports(diagram), "{key} 的 supports 依据失效");
            let page = page_text(source, meta);
            assert!(
                page.contains(&refusal_reason(diagram)),
                "{key} 页面缺少 limu-ascii 拒绝原因"
            );
            assert!(
                page.contains("上游能力表：limu_ascii::supports"),
                "{key} 页面缺少 supports() 依据"
            );
            match expected_route {
                ExpectedRoute::Fallback => {
                    assert_eq!(
                        meta.route,
                        MatrixRoute::MermaidTextFallback { diagram },
                        "{key} 应为 mermaid-text 回退页"
                    );
                    for width in LIMU_WIDTHS {
                        let section =
                            inline_section(RenderEngine::MermaidText, source, mode, width)
                                .unwrap_or_else(|error| {
                                    panic!("{key} @ {width} 列回退失败：{error}")
                                });
                        assert_eq!(section.engine, RenderEngine::MermaidText);
                        assert_eq!(section.requested_width, width);
                        assert!(!section.lines.is_empty(), "{key} 回退输出为空");
                        assert!(
                            page.contains(&format!("mermaid-text @ {width} 列")),
                            "{key} 页面缺少 {width} 列回退段"
                        );
                        assert!(
                            page.contains(&format!(
                                "结果：{} 行 × {} 列",
                                section.lines.len(),
                                section.cols
                            )),
                            "{key} 页面未展示 {width} 列回退行列数"
                        );
                    }
                    assert!(page.contains("后端：mermaid-text（按图型回退）"));
                    assert_eq!(
                        page.matches("· mermaid-text").count(),
                        2,
                        "{key} 页面必须展示两档真实回退结果"
                    );
                    assert!(!page.contains("limu @"), "{key} 不能伪造 limu 输出");
                }
                ExpectedRoute::SourceOnly => {
                    assert_eq!(
                        meta.route,
                        MatrixRoute::SourceOnly { diagram },
                        "{key} 应为 SourceOnly 页"
                    );
                    assert_eq!(mode, DiagramMode::SourceOnly);
                    assert!(page.contains("源码视图"));
                    for line in source.lines() {
                        assert!(page.contains(line), "{key} SourceOnly 页缺少源码行");
                    }
                    assert!(!page.contains("limu @"), "{key} 不能伪造 limu 输出");
                    assert!(
                        !page.contains("mermaid-text @"),
                        "{key} SourceOnly 不应回退渲染"
                    );
                }
            }
        }
    }

    #[test]
    fn matrix_renders_80_and_40_columns_as_two_real_layouts() {
        let story = story("mermaid-matrix");
        let (source, meta) = matrix_content(variant(story, "sequence").initial);
        let mode = stream::detect_mode(source, true);
        let wide =
            inline_section(RenderEngine::Limu, source, mode, LIMU_WIDTHS[0]).expect("80 列布局");
        let narrow =
            inline_section(RenderEngine::Limu, source, mode, LIMU_WIDTHS[1]).expect("40 列布局");
        assert_ne!(wide.lines, narrow.lines, "两档必须产生不同的实际布局");
        assert!(wide.cols > LIMU_WIDTHS[1], "80 列档应保留宽时序布局");
        assert!(
            narrow.cols <= LIMU_WIDTHS[1],
            "40 列档应重排进请求列宽：{}",
            narrow.cols
        );
        let page = page_text(source, meta);
        assert!(page.contains("已截断：共 30 行"), "80 列档裁剪总数");
        assert!(page.contains("已截断：共 40 行"), "40 列档裁剪总数");
    }
}
