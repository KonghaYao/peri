//! Doctor 页签渲染。

use peri_middlewares::mcp::DiagnosticStatus;
use peri_theme::theme::ThemeDefinition;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::text::Span;

use super::state::{DoctorFilter, DoctorState};
use crate::i18n;

/// 树主体在 ScrollView 内容里的起始行：页签、汇总、空行各占 1 行。
pub(super) const TREE_START_ROW: usize = 3;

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

pub(crate) fn render_doctor(
    lines: &mut Vec<Line<'static>>,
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
    lines.push(Line::from(vec![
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
    lines.push(Line::from(""));

    if doctor.loading {
        lines.push(Line::from(i18n::tr("panel-mcp-doctor-loading")).style(muted));
    } else if doctor.report.is_none() {
        lines.push(Line::from(i18n::tr("panel-mcp-doctor-empty")).style(muted));
    } else if doctor.visible.is_empty() {
        lines.push(Line::from(i18n::tr("panel-mcp-doctor-no-rows")).style(muted));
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
            lines.push(Line::from(vec![
                Span::styled(format!(" {cursor} {indent}{marker} "), title),
                Span::styled(
                    format!("{}{blocking} ", status_label(row.status)),
                    status_style,
                ),
                Span::styled(row.message.clone(), name_style),
            ]));
        }
    }

    if let Some(feedback) = doctor.feedback.as_ref() {
        lines.push(Line::from(""));
        lines.push(Line::from(feedback.clone()).style(warning));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(i18n::tr("panel-mcp-doctor-hint")).style(dim));
}
