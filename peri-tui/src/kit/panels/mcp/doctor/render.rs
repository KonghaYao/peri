//! Doctor 页签渲染。

use peri_middlewares::mcp::DiagnosticStatus;
use peri_theme::theme::ThemeDefinition;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use super::state::{DoctorFilter, DoctorState, VisibleRow};
use crate::i18n;

/// 固定头部行数：页签、汇总、表头、空行。
pub(super) const HEADER_ROWS: usize = 4;
/// 底部固定行数：空行 + 提示。
pub(super) const FOOTER_ROWS: usize = 2;
/// 底部固定行数（带反馈）：空行 + 反馈 + 空行 + 提示。
pub(super) const FOOTER_ROWS_WITH_FEEDBACK: usize = 4;

/// 状态列宽：emoji 2 格 + 阻塞标记 1 格。
const STATUS_CELL_WIDTH: usize = 3;
/// 检查项列起点：空格 + 光标 + 空格 + 状态列 + 分隔。
const TREE_COL_START: usize = 1 + 1 + 1 + STATUS_CELL_WIDTH + 1;

fn status_icon(status: DiagnosticStatus) -> &'static str {
    match status {
        DiagnosticStatus::Pass => "✅",
        DiagnosticStatus::Warn => "⚠️",
        DiagnosticStatus::Fail => "❌",
        DiagnosticStatus::Unknown => "❓",
        DiagnosticStatus::Skip => "⏭️",
    }
}

/// 状态单元格定宽：emoji 宽度因字体而异，按显示宽度补空格；阻塞标记占最后一格。
fn status_cell(status: DiagnosticStatus, blocking: bool) -> String {
    let icon = status_icon(status);
    let pad = 2usize.saturating_sub(UnicodeWidthStr::width(icon));
    let flag = if blocking { '!' } else { ' ' };
    format!("{icon}{}{flag}", " ".repeat(pad))
}

/// 根行必须带实例名：同一 scope/transport 的两个实例摘要完全相同，
/// 只显示 message 会看起来像重复行。
fn row_label(row: &VisibleRow) -> String {
    match (row.depth, row.instance.as_deref()) {
        (0, Some(instance)) => format!("{instance}  {}", row.message),
        _ => row.message.clone(),
    }
}

pub(crate) fn render_doctor(
    header: &mut Vec<Line<'static>>,
    body: &mut Vec<Line<'static>>,
    footer: &mut Vec<Line<'static>>,
    doctor: &DoctorState,
    theme: &ThemeDefinition,
) {
    let muted = Style::new().fg(theme.semantic.text.muted);
    let primary = Style::new().fg(theme.semantic.text.primary);
    let title = Style::new().fg(theme.component.panel.title).bold();
    let dim = Style::new().fg(theme.semantic.text.dim);
    let warning = Style::new().fg(theme.semantic.status.warning);
    let error = Style::new().fg(theme.semantic.status.error);
    let success = Style::new().fg(theme.semantic.status.success);

    let filter_label = match doctor.filter {
        DoctorFilter::All => i18n::tr("panel-mcp-doctor-filter-all"),
        DoctorFilter::Problems => i18n::tr("panel-mcp-doctor-filter-problems"),
    };
    header.push(Line::from(vec![
        Span::styled(i18n::tr("panel-mcp-doctor-summary"), muted),
        Span::styled(
            i18n::tr_args(
                "panel-mcp-doctor-problems",
                &[(
                    "count".into(),
                    fluent_bundle::FluentValue::from(doctor.problem_count() as i64),
                )],
            ),
            if doctor.problem_count() > 0 {
                warning
            } else {
                success
            },
        ),
        Span::styled(format!("  ·  {filter_label}"), dim),
    ]));
    // 表头与行前缀共用 TREE_COL_START：状态列定宽，检查项列从同一列开始。
    let status_head = i18n::tr("panel-mcp-doctor-col-status");
    let item_head = i18n::tr("panel-mcp-doctor-col-item");
    let pad = TREE_COL_START
        .saturating_sub(UnicodeWidthStr::width(status_head.as_str()))
        .max(1);
    header.push(Line::from(vec![
        Span::styled(status_head, dim),
        Span::styled(format!("{}{item_head}", " ".repeat(pad)), dim),
    ]));
    header.push(Line::from(""));

    if doctor.loading {
        body.push(Line::from(i18n::tr("panel-mcp-doctor-loading")).style(muted));
    } else if doctor.report.is_none() {
        body.push(Line::from(i18n::tr("panel-mcp-doctor-empty")).style(muted));
    } else if doctor.visible.is_empty() {
        body.push(Line::from(i18n::tr("panel-mcp-doctor-no-rows")).style(muted));
    } else {
        for (i, row) in doctor.visible.iter().enumerate() {
            let selected = i == doctor.selected;
            let cursor = if selected { ">" } else { " " };
            let indent = "  ".repeat(row.depth);
            let marker = if row.has_children {
                if doctor.is_expanded(row) {
                    "▾"
                } else {
                    "▸"
                }
            } else {
                "•"
            };
            let status_style = match row.status {
                DiagnosticStatus::Pass => success,
                DiagnosticStatus::Warn => warning,
                DiagnosticStatus::Fail => error,
                DiagnosticStatus::Unknown | DiagnosticStatus::Skip => muted,
            };
            let name_style = if selected { title } else { primary };
            body.push(Line::from(vec![
                Span::styled(format!(" {cursor} "), title),
                Span::styled(status_cell(row.status, row.blocking), status_style),
                Span::styled(format!(" {indent}{marker} "), title),
                Span::styled(row_label(row), name_style),
            ]));
        }
    }

    if let Some(feedback) = doctor.feedback.as_ref() {
        footer.push(Line::from(""));
        footer.push(Line::from(feedback.clone()).style(warning));
    }
    footer.push(Line::from(""));
    footer.push(Line::from(i18n::tr("panel-mcp-doctor-hint")).style(dim));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(depth: usize, instance: Option<&str>, message: &str) -> VisibleRow {
        VisibleRow {
            id: "id".into(),
            instance: instance.map(str::to_string),
            depth,
            message: message.into(),
            status: DiagnosticStatus::Pass,
            blocking: false,
            has_children: depth == 0,
        }
    }

    #[test]
    fn root_rows_with_same_summary_stay_distinguishable() {
        let alpha = row(
            0,
            Some("alpha"),
            "global · streamable-http · dependencies ok (static)",
        );
        let beta = row(
            0,
            Some("beta"),
            "global · streamable-http · dependencies ok (static)",
        );
        assert_ne!(row_label(&alpha), row_label(&beta));
        assert!(row_label(&alpha).starts_with("alpha"));
        // 子行已由缩进归属父实例，不再重复实例名。
        let child = row(1, Some("alpha"), "env.TOKEN is set");
        assert_eq!(row_label(&child), "env.TOKEN is set");
    }

    #[test]
    fn status_cells_keep_a_fixed_column_width() {
        for status in [
            DiagnosticStatus::Pass,
            DiagnosticStatus::Warn,
            DiagnosticStatus::Fail,
            DiagnosticStatus::Unknown,
            DiagnosticStatus::Skip,
        ] {
            assert_eq!(
                UnicodeWidthStr::width(status_cell(status, false).as_str()),
                STATUS_CELL_WIDTH,
                "{status:?}"
            );
            assert_eq!(
                UnicodeWidthStr::width(status_cell(status, true).as_str()),
                STATUS_CELL_WIDTH,
                "blocking {status:?}"
            );
        }
    }
}
