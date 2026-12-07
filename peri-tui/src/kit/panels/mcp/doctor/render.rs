//! Doctor 页签渲染。

use peri_middlewares::mcp::DiagnosticStatus;
use peri_theme::theme::ThemeDefinition;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::text::Span;

use super::state::{DoctorFilter, DoctorState, VisibleRow};
use crate::i18n;

/// 固定头部行数：页签、汇总、空行。
pub(super) const HEADER_ROWS: usize = 3;
/// 底部固定行数：空行 + 提示。
pub(super) const FOOTER_ROWS: usize = 2;
/// 底部固定行数（带反馈）：空行 + 反馈 + 空行 + 提示。
pub(super) const FOOTER_ROWS_WITH_FEEDBACK: usize = 4;

fn status_label(status: DiagnosticStatus) -> String {
    let key = match status {
        DiagnosticStatus::Pass => "panel-mcp-doctor-status-pass",
        DiagnosticStatus::Warn => "panel-mcp-doctor-status-warn",
        DiagnosticStatus::Fail => "panel-mcp-doctor-status-fail",
        DiagnosticStatus::Unknown => "panel-mcp-doctor-status-unknown",
        DiagnosticStatus::Skip => "panel-mcp-doctor-status-skip",
    };
    i18n::tr(key)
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
            let blocking = if row.blocking { " !" } else { "" };
            body.push(Line::from(vec![
                Span::styled(format!(" {cursor} {indent}{marker} "), title),
                Span::styled(
                    format!("{}{blocking} ", status_label(row.status)),
                    status_style,
                ),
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
}
