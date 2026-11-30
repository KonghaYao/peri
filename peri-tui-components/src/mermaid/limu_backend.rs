//! limu 后端：`limu` 解析与布局，`limu-ascii` 把场景画成字符图。
//!
//! 与 [`super::frame`] 的 mermaid-text 路径并列的**第二后端**，只负责单张整图的
//! 排版；流式识别、几何缓存与消息区调度仍由既有模块持有。默认策略仍是
//! mermaid-text，本后端只在 `EnginePolicy` 选中 limu（环境变量或显式注入）时使用，
//! 分派见 [`super::engine`]。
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

/// `limu-ascii` 后端当前能绘制的图型。
///
/// 与 `Cargo.toml` 的 feature 保持一致：只编译 `flowchart`、`sequence`、
/// `block` 三类解析器。其余图型必须继续走 mermaid-text/概览，不能按覆盖值
/// 误派到 limu（否则会在 parse 阶段报 `unsupported-diagram`）。
#[must_use]
pub fn supported(mode: DiagramMode) -> bool {
    matches!(
        mode,
        DiagramMode::Flowchart | DiagramMode::Sequence | DiagramMode::Block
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
    /// 图型能排版，但 limu-ascii 不画它：字符输出会误导。
    ///
    /// 本后端只编译 `flowchart`、`sequence`、`block` 三类图型，其余类型在 limu
    /// 解析阶段就以 `unsupported-diagram` 拒绝，同样归到这里；文本没有识别出图型
    /// （`diagram` 为空）仍算 [`Self::Source`]。
    Unsupported {
        /// 图型名：limu-ascii 的场景名，或 limu 识别出的 Mermaid 类型名。
        diagram: String,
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
    let diagram =
        limu::parse(source, &limu::ParseOptions::default()).map_err(LimuRenderError::from_limu)?;
    let scene = diagram
        .layout(&options)
        .map_err(LimuRenderError::from_limu)?;
    // 绘制选项保持 limu-ascii 默认（Unicode 框线、compact）。实测 block 的嵌套
    // 分组在 compact=false 下仍以共享边框呈现，只是整体从 52×11 放大到 109×18，
    // 可读性没有提升，所以不为 block 特判。
    let rendered =
        limu_ascii::render(&scene, &AsciiOptions::default()).map_err(LimuRenderError::from)?;
    if rendered.trim().is_empty() {
        return Err(LimuRenderError::Empty);
    }
    Ok(rendered)
}

#[cfg(test)]
#[path = "limu_backend_test.rs"]
mod tests;
