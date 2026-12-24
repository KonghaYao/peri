//! 内联预览、闭合终稿与详情全图共用 limu 的解析和绘制入口。

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use super::frame::{FailureKind, OverviewGate, RenderFailure, RenderOutput};
use super::limu_backend::{self, LimuBudget, LimuErrorCode, LimuRenderError};
pub use super::stream::detect_mode;
use super::stream::{DiagramMode, strip_frontmatter, validate_final};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Surface {
    /// 聊天内联 / 历史重建：概览门控 + 行预算。
    Inline,
    /// 详情全图：不裁剪。
    Full,
}

pub fn render_inline(
    source: &str,
    mode: DiagramMode,
    width: usize,
) -> Result<RenderOutput, RenderFailure> {
    render(source, mode, width, Surface::Inline)
}

pub fn render_final(
    source: &str,
    mode: DiagramMode,
    width: usize,
) -> Result<RenderOutput, RenderFailure> {
    validate_final(source, mode).map_err(RenderFailure::new)?;
    render_inline(source, mode, width)
}

pub fn render_full(
    source: &str,
    mode: DiagramMode,
    width: usize,
) -> Result<RenderOutput, RenderFailure> {
    render(source, mode, width, Surface::Full)
}

fn render(
    source: &str,
    mode: DiagramMode,
    width: usize,
    surface: Surface,
) -> Result<RenderOutput, RenderFailure> {
    if surface == Surface::Full {
        enforce_full_source_budget(source.len())?;
    }
    if !limu_backend::supported(mode) {
        return Err(RenderFailure::with_kind(
            FailureKind::Unsupported,
            "diagram type is not drawn inline",
        ));
    }
    // 解析、概览、排版都在同一隔离边界内，畸形输入不能终止预览线程。
    let output = catch_unwind(AssertUnwindSafe(|| {
        render_limu(strip_frontmatter(source), mode, width, surface)
    }))
    .map_err(|payload| {
        let reason = panic_reason(&*payload);
        tracing::error!(target: "mermaid", panic = %reason, mode = ?mode, "limu render panicked");
        RenderFailure::new(format!("limu 渲染异常：{reason}"))
    })??;
    if surface == Surface::Full {
        enforce_full_output_budget(super::layout::geometry_bytes(output.lines()))?;
    }
    Ok(output)
}

/// 详情全图源码上限：与预览调度使用同一个 `MAX_LAYOUT_SOURCE_BYTES`。
fn enforce_full_source_budget(bytes: usize) -> Result<(), RenderFailure> {
    if bytes > super::layout::MAX_LAYOUT_SOURCE_BYTES {
        return Err(RenderFailure::with_kind(
            FailureKind::Budget,
            "diagram source exceeds the layout budget",
        ));
    }
    Ok(())
}

/// 详情全图输出上限：与预览 `complete` 使用同一个 `MAX_LAYOUT_OUTPUT_BYTES`。
fn enforce_full_output_budget(bytes: usize) -> Result<(), RenderFailure> {
    if bytes > super::layout::MAX_LAYOUT_OUTPUT_BYTES {
        return Err(RenderFailure::with_kind(
            FailureKind::Budget,
            "rendered diagram exceeds the layout budget",
        ));
    }
    Ok(())
}

fn render_limu(
    source: &str,
    mode: DiagramMode,
    layout_width: usize,
    surface: Surface,
) -> Result<RenderOutput, RenderFailure> {
    let budget = LimuBudget::default();
    let diagram = limu_backend::parse_diagram(source, budget).map_err(limu_failure)?;
    let gate = (surface == Surface::Inline && mode == DiagramMode::Flowchart)
        .then(|| OverviewGate::new(&diagram));
    if let Some(overview) = gate.as_ref().and_then(|gate| gate.preferred(layout_width)) {
        return Ok(overview);
    }
    let width = u16::try_from(layout_width).unwrap_or(u16::MAX);
    let scene = limu_backend::layout_diagram(&diagram, width, budget).map_err(limu_failure)?;
    let rendered = limu_backend::draw_scene(&scene, budget).map_err(limu_failure)?;
    let mut lines = limu_lines(&rendered);
    if let Some(overview) = gate
        .as_ref()
        .and_then(|gate| gate.tall(lines.len(), layout_width))
    {
        return Ok(overview);
    }
    // 非 flowchart 的 limu 图没有语义概览：超过消息区行预算时只保留前 20 行，
    // 总行数通过独立的 `Clipped` 元数据上报（消息区在帧底追加提示行，不替换
    // 已有行）；详情全图不受影响。
    let clipped = if surface == Surface::Inline
        && mode != DiagramMode::Flowchart
        && lines.len() > super::overview::OVERVIEW_ROW_BUDGET
    {
        let total = lines.len();
        lines.truncate(super::overview::OVERVIEW_ROW_BUDGET - 1);
        Some(total)
    } else {
        None
    };
    Ok(match clipped {
        Some(total) => RenderOutput::from_clipped_lines(Arc::new(lines), total),
        None => RenderOutput::from_lines(Arc::new(lines)),
    })
}

pub(crate) fn limu_failure(error: LimuRenderError) -> RenderFailure {
    let kind = match &error {
        LimuRenderError::Unsupported { .. } => FailureKind::Unsupported,
        LimuRenderError::Budget { .. } => FailureKind::Budget,
        LimuRenderError::Empty => FailureKind::Empty,
        LimuRenderError::Source { code, .. } => match code {
            LimuErrorCode::Unsupported => FailureKind::Unsupported,
            LimuErrorCode::Limit => FailureKind::Budget,
            LimuErrorCode::Syntax | LimuErrorCode::Semantic => FailureKind::Syntax,
        },
    };
    RenderFailure::with_kind(kind, error.to_string())
}

fn limu_lines(rendered: &str) -> Vec<String> {
    rendered
        .trim_end_matches(['\n', '\r'])
        .lines()
        .map(str::to_string)
        .collect()
}

fn panic_reason(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-string panic payload".to_string())
}

#[cfg(test)]
#[path = "engine_test.rs"]
mod tests;
