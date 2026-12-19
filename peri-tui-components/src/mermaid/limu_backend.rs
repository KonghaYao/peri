//! limu 后端：`limu` 解析与布局，`limu-ascii` 把场景画成字符图。
//!
//! 与 [`super::frame`] 的 mermaid-text 路径并列的**第二后端**，只负责单张整图的
//! 排版；流式识别、几何缓存与消息区调度仍由既有模块持有。limu-ascii 0.2.2 可画
//! 的 33 类图型都是默认后端（含原被拒绝的 pie/gantt/xychart/gitGraph/sankey/packet/
//! radar/treeView）；parse/绘制失败仍按策略回退 mermaid-text，分派见 [`super::engine`]。
//!
//! `limu` 的 `layout::Options::max_width` 以布局单位（像素）计，终端列宽先按
//! [`limu_ascii::Cells`] 的单元格宽度换算；`limu-ascii` 要求布局与绘制用同一组
//! `Cells`，否则行高与列宽对不上。
//!
//! 方向始终按作者声明：`keep_direction` 关掉 limu 的「横向放不下就改纵向重排」。
//! `flowchart LR` 在任何列宽下都保持横向；limu 不截断输出，超出请求列宽的部分由
//! 调用方按实际字符宽横向滚动。

use limu::layout::Options;
use limu_ascii::{Cells, Options as AsciiOptions};

use super::stream::DiagramMode;

/// limu 文本上限：沿用上游默认（UTF-16 码元），不因 128 KiB 的字节门而放宽。
///
/// 纯 ASCII 源码 128 KiB = 13.1 万码元，会先由 limu 的 `limit` 拒绝；CJK 源码
/// 约 3 B/字，128 KiB ≈ 4.3 万字，由 [`super::layout::MAX_LAYOUT_SOURCE_BYTES`]
/// 先挡。两者取更严者，不额外增加解析内存。
pub const MAX_LIMU_SOURCE_UTF16: usize = limu::DEFAULT_LIMIT;
/// limu 解析的边数上限：dense 样图 175 条的 11 倍，收紧自上游默认 5000。
///
/// `A & B --> C & D` 会按扇出乘出边，上游放开 5000 是为了大图；终端字符图
/// 不需要那么密的边，收紧后仍覆盖真实样图。
pub const MAX_LIMU_EDGES: usize = 2_000;
/// 单张场景的条目上限（节点 / 边 / 组 / 文本 / 标记合计），layout 后、draw 前检查。
pub const MAX_SCENE_ITEMS: usize = 20_000;
/// 绘制网格的格子上限（`cols × rows`，按 limu-ascii 口径各 +1）。
///
/// limu-ascii 在 draw 入口一次性分配 `cols×rows` 的 `Cell` 网格（约 12 B/格），
/// 上限 1M 格约 12 MiB 峰值；超出部分本应由绘制后的输出上限兜底，这里提前
/// 用下界估计拒绝，避免先分配再发现放不下。
pub const MAX_DRAW_CELLS: usize = 1_000_000;

/// 一次 limu 渲染的内存预算。常量集中在 [`super::layout`] 与本节，测试可注入更严
/// 的取值验证降级路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimuBudget {
    /// 解析文本上限（UTF-16 码元）。
    pub max_source_utf16: usize,
    /// 解析边数上限。
    pub max_edges: usize,
    /// 场景条目上限：layout 完成后、draw 之前的门。
    ///
    /// 它限制绘制阶段的条目规模，不约束 layout 时间或内存——layout 的输入
    /// 规模由 [`Self::max_source_utf16`] 与 [`Self::max_edges`] 在 parse 阶段
    /// 收紧。dense 非 flowchart 图的 layout 成本见 release 延迟验收。
    pub max_scene_items: usize,
    /// 绘制网格上限。
    pub max_draw_cells: usize,
}

impl Default for LimuBudget {
    fn default() -> Self {
        Self {
            max_source_utf16: MAX_LIMU_SOURCE_UTF16,
            max_edges: MAX_LIMU_EDGES,
            max_scene_items: MAX_SCENE_ITEMS,
            max_draw_cells: MAX_DRAW_CELLS,
        }
    }
}

/// `limu-ascii` 后端当前能绘制的图型。
///
/// 与 `Cargo.toml` 的 feature 保持一致：编译全部 33 类解析器，limu-ascii 0.2.2
/// 全部可画。`Unknown`/`SourceOnly` 与未编译图型不在此表，不能按覆盖值误派到
/// limu（否则会在 parse 阶段报 `unsupported-diagram`）。
#[must_use]
pub fn supported(mode: DiagramMode) -> bool {
    matches!(
        mode,
        DiagramMode::Flowchart
            | DiagramMode::Sequence
            | DiagramMode::Block
            | DiagramMode::State
            | DiagramMode::Class
            | DiagramMode::Er
            | DiagramMode::Mindmap
            | DiagramMode::Architecture
            | DiagramMode::Journey
            | DiagramMode::Timeline
            | DiagramMode::Quadrant
            | DiagramMode::Requirement
            | DiagramMode::Kanban
            | DiagramMode::C4
            | DiagramMode::AgentFlow
            | DiagramMode::Cynefin
            | DiagramMode::EventModeling
            | DiagramMode::Info
            | DiagramMode::Ishikawa
            | DiagramMode::Railroad
            | DiagramMode::Swimlane
            | DiagramMode::Treemap
            | DiagramMode::UseCase
            | DiagramMode::Venn
            | DiagramMode::Wardley
            | DiagramMode::Pie
            | DiagramMode::Gantt
            | DiagramMode::GitGraph
            | DiagramMode::Sankey
            | DiagramMode::XyChart
            | DiagramMode::Packet
            | DiagramMode::Radar
            | DiagramMode::TreeView
    )
}

/// limu 错误码的类型化镜像。
///
/// 失败类别只在这里判断一次，不依赖展示文本或字符串比较。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimuErrorCode {
    /// 未知或未编译的图型。
    Unsupported,
    /// 文本无法解析。
    Syntax,
    /// 能解析但语义不成立。
    Semantic,
    /// 超出 limu 的长度/规模上限。
    Limit,
}

impl LimuErrorCode {
    /// limu 自己写出的错误码文本，如 `unsupported-diagram`。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported-diagram",
            Self::Syntax => "syntax",
            Self::Semantic => "semantic",
            Self::Limit => "limit",
        }
    }

    fn from_limu(code: limu::ErrorCode) -> Self {
        match code {
            limu::ErrorCode::UnsupportedDiagram => Self::Unsupported,
            limu::ErrorCode::Syntax => Self::Syntax,
            limu::ErrorCode::Semantic => Self::Semantic,
            limu::ErrorCode::Limit => Self::Limit,
        }
    }
}

/// limu 后端渲染失败。
///
/// 三种失败分别对应不同的恢复动作：源码或布局有错时展示短原因；图型不支持字符
/// 绘制时保留 mermaid-text 或概览路径；输出为空时继续当作无帧处理。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimuRenderError {
    /// 解析或布局失败，保留 limu 的错误码、消息与位置（无位置时行列都是 0）。
    Source {
        /// 类型化的 limu 错误码。
        code: LimuErrorCode,
        /// limu 给出的错误说明。
        message: String,
        /// 出错的行，从 1 开始；0 表示没有位置。
        line: usize,
        /// 出错的列，从 1 开始，按 UTF-16 码元计；0 表示没有位置。
        column: usize,
    },
    /// 图型能排版，但 limu-ascii 不画它，或 limu 明确报告未支持图型。
    ///
    /// limu-ascii 0.2.2 已可画全部 33 类，这里保留类型化边界：解析阶段识别到但
    /// 未编译/未支持的图型，以及上游未来可能重新加入的字符图拒绝，继续归到这里；
    /// 文本没有识别出图型（`diagram` 为空）仍算 [`Self::Source`]。
    Unsupported {
        /// 图型名：limu-ascii 的场景名，或 limu 识别出的 Mermaid 类型名。
        diagram: String,
    },
    /// 场景超出绘制前预算：条目或格数超过 [`LimuBudget`]。
    ///
    /// 短原因直接展示给用户；不 panic，也不进入绘制。
    Budget {
        /// 越界项与上限，如 `scene items 25000 > 20000`。
        reason: String,
    },
    /// 布局成功但没有任何可画的字符。
    Empty,
}

impl LimuRenderError {
    fn from_limu(error: limu::Error) -> Self {
        if error.code == limu::ErrorCode::UnsupportedDiagram
            && let Some(diagram) = error.mermaid_type
        {
            return Self::Unsupported {
                diagram: diagram.to_owned(),
            };
        }
        Self::Source {
            code: LimuErrorCode::from_limu(error.code),
            message: error.message,
            line: error.line,
            column: error.column,
        }
    }
}

impl From<limu_ascii::Unsupported> for LimuRenderError {
    fn from(unsupported: limu_ascii::Unsupported) -> Self {
        Self::Unsupported {
            diagram: unsupported.diagram,
        }
    }
}

impl std::fmt::Display for LimuRenderError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Source {
                code,
                message,
                line,
                column,
            } => {
                let code = code.as_str();
                if *line == 0 {
                    write!(formatter, "limu {code}: {message}")
                } else {
                    write!(
                        formatter,
                        "limu {code}（第 {line} 行第 {column} 列）：{message}"
                    )
                }
            }
            Self::Unsupported { diagram } => {
                write!(formatter, "limu-ascii 不支持 {diagram} 图")
            }
            Self::Budget { reason } => {
                write!(formatter, "limu 场景超出绘制预算：{reason}")
            }
            Self::Empty => formatter.write_str("limu 排版结果为空"),
        }
    }
}

impl std::error::Error for LimuRenderError {}

/// 把整份 Mermaid 源码按 `width` 列排版成字符图，行尾不留空格。
///
/// `width` 为 0 时不设宽度上限，与 [`super::frame::render_source`] 对 0 的处理一致；
/// 图比 `width` 更宽时 limu 不会截断，也不会自动换向，调用方按实际字符宽横向滚动。
/// 返回值保留 limu-ascii 的结尾换行。
pub fn render_limu(source: &str, width: u16) -> Result<String, LimuRenderError> {
    render_limu_with(source, width, LimuBudget::default())
}

/// 带显式预算的整图渲染：parse 阶段收紧文本/边数，layout 后、draw 前检查
/// 场景条目与网格规模。layout 不在条目门之前重复执行。
pub fn render_limu_with(
    source: &str,
    width: u16,
    budget: LimuBudget,
) -> Result<String, LimuRenderError> {
    let scene = layout_scene(source, width, budget)?;
    draw_scene(&scene, budget)
}

/// 解析并布局，返回场景。parse 阶段由文本/边数上限约束输入规模；layout 会
/// 完整执行，`max_scene_items` 只在返回前决定是否继续进入绘制，不限制 layout
/// 本身的耗时或内存。
pub fn layout_scene(
    source: &str,
    width: u16,
    budget: LimuBudget,
) -> Result<limu::scene::Scene, LimuRenderError> {
    let cells = Cells::default();
    let options = Options {
        measurer: &cells,
        font_size: cells.font_size(),
        snap: Some(cells.grid()),
        max_width: if width == 0 {
            f64::INFINITY
        } else {
            f64::from(width) * cells.width
        },
        // 保持作者声明的方向：横向图放不下时 limu 仍按横向排版，超宽部分由调用方
        // 横向滚动。自动转纵向会改变 `flowchart LR` 的语义布局，不作为渲染选项。
        keep_direction: true,
        ..Options::default()
    };
    let parse_options = limu::ParseOptions {
        limit: Some(budget.max_source_utf16),
        max_edges: Some(budget.max_edges),
        ..limu::ParseOptions::default()
    };
    let diagram = limu::parse(source, &parse_options).map_err(LimuRenderError::from_limu)?;
    let scene = diagram
        .layout(&options)
        .map_err(LimuRenderError::from_limu)?;
    if scene.items.len() > budget.max_scene_items {
        return Err(LimuRenderError::Budget {
            reason: format!(
                "scene items {} > {}",
                scene.items.len(),
                budget.max_scene_items
            ),
        });
    }
    Ok(scene)
}

/// 把已经排版好的场景画成字符图；网格格数超过预算时直接失败。
///
/// limu-ascii 在 draw 入口一次性分配 `cols×rows` 网格，这里用同一口径估算
/// 下界（各自 +1）后再调用绘制。绘制中为超宽标签补列、为多行标签插行的
/// 额外开销由调用方输出字节上限兜底。
pub fn draw_scene(
    scene: &limu::scene::Scene,
    budget: LimuBudget,
) -> Result<String, LimuRenderError> {
    let cells = Cells::default();
    let cols = (scene.width / cells.width).round().max(0.0) as usize + 1;
    let rows = (scene.height / cells.height).round().max(0.0) as usize + 1;
    let grid_cells = cols.saturating_mul(rows);
    if grid_cells > budget.max_draw_cells {
        return Err(LimuRenderError::Budget {
            reason: format!(
                "draw grid {cols}x{rows} = {grid_cells} cells > {}",
                budget.max_draw_cells
            ),
        });
    }
    // 绘制选项保持 limu-ascii 默认（Unicode 框线、compact）。实测 block 的嵌套
    // 分组在 compact=false 下仍以共享边框呈现，只是整体从 52×11 放大到 109×18，
    // 可读性没有提升，所以不为 block 特判。
    let rendered =
        limu_ascii::render(scene, &AsciiOptions::default()).map_err(LimuRenderError::from)?;
    if rendered.trim().is_empty() {
        return Err(LimuRenderError::Empty);
    }
    Ok(rendered)
}

#[cfg(test)]
#[path = "limu_backend_test.rs"]
mod tests;
