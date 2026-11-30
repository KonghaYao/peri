//! Mermaid 终稿渲染：纯函数，输入是整份源码与正文列宽。
//!
//! [Why 每次整份输入] 上游 0.58.0 没有增量解析；增量识别由 [`super::stream`] 持有，
//! 这里只负责把「已经可信的整段前缀」确定性排版成字符图。

use std::sync::Arc;

use mermaid_text::RenderOptions;

use super::engine::RenderEngine;
use super::stream::{DiagramMode, strip_frontmatter, validate_final};

/// 排版失败类别。调用方据此决定展示方式：预览阶段的 limu 语法失败保留上一帧，
/// 终稿失败给出短原因；`Unsupported` 是能力边界，不是语法错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Syntax,
    Unsupported,
    Budget,
    Empty,
}

/// 排版失败。`reason` 已压缩成单行短文案，直接展示给用户。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderFailure {
    reason: String,
    kind: FailureKind,
}

impl RenderFailure {
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self::with_kind(FailureKind::Syntax, reason)
    }

    #[must_use]
    pub fn with_kind(kind: FailureKind, reason: impl Into<String>) -> Self {
        let reason: String = reason.into();
        Self {
            reason: truncate_reason(&reason),
            kind,
        }
    }

    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }

    #[must_use]
    pub fn kind(&self) -> FailureKind {
        self.kind
    }
}

impl std::fmt::Display for RenderFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.reason)
    }
}

/// 一份可发布的字符图。行文本保持上游输出，不做额外着色。
///
/// `engine` 是**实际生产者**：limu 在 `Unsupported` 时透明回退 mermaid-text，
/// 帧仍要按 mermaid-text 处理（横滚策略与诊断都以它为准）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderOutput {
    lines: Arc<Vec<String>>,
    engine: RenderEngine,
    clipped: Option<usize>,
}

impl RenderOutput {
    #[must_use]
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    #[must_use]
    pub fn from_lines(lines: Arc<Vec<String>>, engine: RenderEngine) -> Self {
        Self {
            lines,
            engine,
            clipped: None,
        }
    }

    /// 内联裁剪后的帧：`lines` 已截到行预算，`total` 是裁剪前的总行数。
    #[must_use]
    pub fn from_clipped_lines(lines: Arc<Vec<String>>, engine: RenderEngine, total: usize) -> Self {
        Self {
            lines,
            engine,
            clipped: Some(total),
        }
    }

    #[must_use]
    pub fn engine(&self) -> RenderEngine {
        self.engine
    }

    /// 裁剪前的总行数；`None` 表示未裁剪。
    #[must_use]
    pub fn clipped(&self) -> Option<usize> {
        self.clipped
    }

    #[must_use]
    pub fn into_lines(self) -> Arc<Vec<String>> {
        self.lines
    }
}

/// 渲染整份 Mermaid 源码。小图先用紧凑间距与严格列宽，超宽时退回常规压缩
/// 一次；大图先给语义概览，避免先排一遍注定放不下的全图。
pub fn render_source(source: &str, width: usize) -> Result<RenderOutput, RenderFailure> {
    // 解析/布局/概览统一使用去掉 frontmatter 的规范源码；mermaid-text 0.58 会把
    // `---` 当未知图型，展示与复制仍由调用方保留原文。
    let source = strip_frontmatter(source);
    let gate = OverviewGate::new(source);
    if let Some(overview) = gate.preferred(width) {
        return Ok(overview);
    }
    let full = render_layout(source, width)?;
    if let Some(overview) = gate.tall(full.lines().len(), width) {
        // 排版后才发现高出内容区：交给同源的语义摘要，不在消息里铺 500 行。
        return Ok(overview);
    }
    Ok(full)
}

/// 「大图先给语义概览」的单一判定点。
///
/// mermaid-text 与 limu 两个字符图后端共用它：概览来源仍是 mermaid-text 的
/// `Graph`（limu 0.2.1 没有公开语义节点/边视图）。构造时解析一次，两个判定
/// 复用同一份概览，避免为同一张图重复 parse。
pub(crate) struct OverviewGate {
    overview: Option<super::overview::Overview>,
}

impl OverviewGate {
    pub(crate) fn new(source: &str) -> Self {
        Self {
            overview: super::overview::build_unchecked(source).ok(),
        }
    }

    /// 图太大、注定放不下时，排版前就改用概览。
    pub(crate) fn preferred(&self, width: usize) -> Option<RenderOutput> {
        self.overview
            .as_ref()
            .filter(|overview| overview.prefers_overview())
            .map(|overview| overview_output(overview, width))
    }

    /// 排版后行数超出内容区时改用概览。
    pub(crate) fn tall(&self, rows: usize, width: usize) -> Option<RenderOutput> {
        if rows <= super::overview::OVERVIEW_ROW_BUDGET {
            return None;
        }
        self.overview
            .as_ref()
            .map(|overview| overview_output(overview, width))
    }
}

fn overview_output(overview: &super::overview::Overview, width: usize) -> RenderOutput {
    // 概览始终由 mermaid-text 的 Graph 派生（limu 0.2.1 没有公开语义视图）。
    RenderOutput::from_lines(
        Arc::new(overview.lines(width, super::overview::OVERVIEW_ROW_BUDGET)),
        RenderEngine::MermaidText,
    )
}

fn render_layout(source: &str, width: usize) -> Result<RenderOutput, RenderFailure> {
    let options = RenderOptions {
        max_width: (width > 0).then_some(width),
        max_width_strict: true,
        gaps_override: Some((1, 0)),
        ..RenderOptions::default()
    };
    let rendered = match mermaid_text::render_with_options(source, &options) {
        Ok(rendered) => rendered,
        Err(mermaid_text::Error::TooWide { .. }) => {
            // 紧凑间距仍放不下：常规压缩只尝试一次，之后交给消息区折行。
            let compressed = RenderOptions {
                max_width: (width > 0).then_some(width),
                max_width_strict: false,
                gaps_override: None,
                ..RenderOptions::default()
            };
            mermaid_text::render_with_options(source, &compressed)
                .map_err(|error| failure_from_mermaid_text(&error))?
        }
        Err(error) => return Err(failure_from_mermaid_text(&error)),
    };
    let trimmed = rendered.trim_end_matches('\n');
    let lines: Vec<String> = trimmed.lines().map(str::to_string).collect();
    if lines.iter().all(|line| line.trim().is_empty()) {
        return Err(RenderFailure::with_kind(
            FailureKind::Empty,
            "rendered diagram is empty",
        ));
    }
    Ok(RenderOutput::from_lines(
        Arc::new(lines),
        RenderEngine::MermaidText,
    ))
}

fn failure_from_mermaid_text(error: &mermaid_text::Error) -> RenderFailure {
    let kind = match error {
        mermaid_text::Error::EmptyInput => FailureKind::Empty,
        mermaid_text::Error::UnsupportedDiagram(_) => FailureKind::Unsupported,
        _ => FailureKind::Syntax,
    };
    RenderFailure::with_kind(kind, error.to_string())
}

/// 闭合终稿：先按图型验收完整语义，再排版。验收失败时不产生可能误导的图。
pub fn render_final(
    source: &str,
    mode: DiagramMode,
    width: usize,
) -> Result<RenderOutput, RenderFailure> {
    if let Err(reason) = validate_final(source, mode) {
        return Err(RenderFailure::new(reason));
    }
    render_source(source, width)
}

/// 详情面板用的完整布局：不经过概览裁剪，保留原始宽高供双轴滚动。
pub fn render_full(source: &str, width: usize) -> Result<RenderOutput, RenderFailure> {
    render_layout(strip_frontmatter(source), width)
}

fn truncate_reason(reason: &str) -> String {
    let single_line = reason.replace(['\n', '\r'], " ");
    let mut truncated: String = single_line.chars().take(160).collect();
    if single_line.chars().count() > 160 {
        truncated.push('…');
    }
    truncated
}

#[cfg(test)]
#[path = "frame_test.rs"]
mod tests;
