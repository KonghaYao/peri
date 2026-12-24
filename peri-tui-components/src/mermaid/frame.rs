//! 可发布的字符图、内联概览与排版失败信息。

use std::sync::Arc;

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderOutput {
    lines: Arc<Vec<String>>,
    clipped: Option<usize>,
}

impl RenderOutput {
    #[must_use]
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    #[must_use]
    pub fn from_lines(lines: Arc<Vec<String>>) -> Self {
        Self {
            lines,
            clipped: None,
        }
    }

    /// 内联裁剪后的帧：`lines` 已截到行预算，`total` 是裁剪前的总行数。
    #[must_use]
    pub fn from_clipped_lines(lines: Arc<Vec<String>>, total: usize) -> Self {
        Self {
            lines,
            clipped: Some(total),
        }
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

/// 大图在布局前直接返回概览，超高图在布局后复用同一份概览。
pub(crate) struct OverviewGate {
    overview: Option<super::overview::Overview>,
}

impl OverviewGate {
    pub(crate) fn new(diagram: &limu::Diagram) -> Self {
        Self {
            overview: super::overview::from_diagram(diagram),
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
    RenderOutput::from_lines(Arc::new(
        overview.lines(width, super::overview::OVERVIEW_ROW_BUDGET),
    ))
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
