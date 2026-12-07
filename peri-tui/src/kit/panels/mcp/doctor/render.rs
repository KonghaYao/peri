//! Doctor 页签渲染。

use peri_middlewares::mcp::DiagnosticStatus;
use peri_theme::theme::ThemeDefinition;
use ratatui_kit::AnyElement;
use ratatui_kit::components::table::{
    HighlightSpacing, RenderTableRow, Table, TableBorderMode, TableCell, TableCellAlignment,
    TableColumn, TableWrapMode,
};
use ratatui_kit::ratatui::layout::Constraint;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::text::Span;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

use super::state::{DoctorFilter, DoctorState, VisibleRow};
use crate::i18n;

/// 固定头部行数：页签、汇总、空行。
pub(super) const HEADER_ROWS: usize = 3;
/// 底部固定行数：空行 + 提示。
pub(super) const FOOTER_ROWS: usize = 2;
/// 底部固定行数（带反馈）：空行 + 反馈 + 空行 + 提示。
pub(super) const FOOTER_ROWS_WITH_FEEDBACK: usize = 4;
/// Grid 表格在数据行之前占用的行数：上边框、表头、表头分隔线。
pub(super) const TABLE_ROWS_BEFORE_DATA: usize = 3;
/// Grid 表格在数据行之后占用的行数：下边框。
pub(super) const TABLE_ROWS_AFTER_DATA: usize = 1;

/// 状态单元格内容宽：emoji 2 格 + 阻塞标记 1 格。
const STATUS_CELL_WIDTH: usize = 3;
/// 状态列宽：光标 + 状态单元格，另留出 en 表头 `status` 的宽度。
const STATUS_COL_WIDTH: u16 = 6;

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
    let pad = STATUS_CELL_WIDTH.saturating_sub(1 + UnicodeWidthStr::width(icon));
    let flag = if blocking { '!' } else { ' ' };
    format!("{icon}{}{flag}", " ".repeat(pad))
}

/// 表格列：状态列定宽，检查项列吃满剩余宽度。
fn table_columns() -> Vec<TableColumn> {
    vec![
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-doctor-col-status")),
            Constraint::Length(STATUS_COL_WIDTH),
        )
        .alignment(TableCellAlignment::Center),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-doctor-col-item")),
            Constraint::Fill(1),
        ),
    ]
}

/// 表格行渲染：第一列光标 + 状态 emoji，第二列树缩进 + 名称。
fn table_renderer(doctor: &DoctorState, theme: &ThemeDefinition) -> RenderTableRow<VisibleRow> {
    let primary = Style::new().fg(theme.semantic.text.primary);
    let title = Style::new().fg(theme.component.panel.title).bold();
    let success = Style::new().fg(theme.semantic.status.success);
    let warning = Style::new().fg(theme.semantic.status.warning);
    let error = Style::new().fg(theme.semantic.status.error);
    let muted = Style::new().fg(theme.semantic.text.muted);
    let selected_id = doctor
        .visible
        .get(doctor.selected)
        .map(|row| row.id.clone());
    // 闭包要 'static，展开态按行预计算，判定仍走 DoctorState::is_expanded 单一入口。
    let expanded: std::collections::HashMap<String, bool> = doctor
        .visible
        .iter()
        .map(|row| (row.id.clone(), doctor.is_expanded(row)))
        .collect();
    Arc::new(move |row: &VisibleRow, _: bool| {
        let selected = selected_id.as_deref() == Some(row.id.as_str());
        let cursor = if selected { ">" } else { " " };
        let status_style = match row.status {
            DiagnosticStatus::Pass => success,
            DiagnosticStatus::Warn => warning,
            DiagnosticStatus::Fail => error,
            DiagnosticStatus::Unknown | DiagnosticStatus::Skip => muted,
        };
        let name_style = if selected { title } else { primary };
        let indent = "  ".repeat(row.depth);
        let marker = if row.has_children {
            if expanded.get(&row.id).copied().unwrap_or(false) {
                "▾"
            } else {
                "▸"
            }
        } else {
            "•"
        };
        vec![
            TableCell::new(Line::from(Span::styled(
                format!("{cursor}{}", status_cell(row.status, row.blocking)),
                status_style,
            )))
            .alignment(TableCellAlignment::Center),
            TableCell::new(Line::from(vec![
                Span::styled(format!("{indent}{marker} "), title),
                Span::styled(row_label(row), name_style),
            ])),
        ]
    })
}

/// Doctor 表格及其占用的 body 行数：高度与元素同源，滚动和命中都按这份高度算。
pub(crate) struct DoctorTable {
    pub element: AnyElement<'static>,
    pub height: u16,
}

/// 诊断树渲染成真正的 Table 组件；加载中/空报告/过滤后无行时返回 None，
/// 由 `render_doctor` 的提示行接管 body。
pub(crate) fn build_table(doctor: &DoctorState, theme: &ThemeDefinition) -> Option<DoctorTable> {
    if doctor.loading || doctor.report.is_none() || doctor.visible.is_empty() {
        return None;
    }
    let row_count = u16::try_from(doctor.visible.len()).unwrap_or(u16::MAX);
    let height = row_count
        .saturating_add(TABLE_ROWS_BEFORE_DATA as u16)
        .saturating_add(TABLE_ROWS_AFTER_DATA as u16);
    let border_style = Style::new().fg(theme.semantic.border.dim);
    let header_style = Style::new().fg(theme.semantic.text.dim);
    let element = ratatui_kit::element!(
        Table<VisibleRow>(
            columns: table_columns(),
            rows: doctor.visible.clone(),
            render_row: Some(table_renderer(doctor, theme)),
            // 选中与按键归 doctor/handler；Table 只负责画。
            active: false,
            width: Constraint::Fill(1),
            height: Constraint::Length(height),
            // 光标由首列内容自己画，不能再用 Table 的选中 gutter（会挤动列宽）。
            highlight_symbol: None,
            highlight_spacing: HighlightSpacing::Never,
            border_mode: TableBorderMode::Grid,
            border_style: Some(border_style),
            header_style: Some(header_style),
            wrap_mode: TableWrapMode::Truncate,
            cell_padding: 1u16,
            header_separator: true,
            row_separator: false,
        )
    )
    .into_any();
    Some(DoctorTable { element, height })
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
    let dim = Style::new().fg(theme.semantic.text.dim);
    let warning = Style::new().fg(theme.semantic.status.warning);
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

    // 有行时正文交给 Table 组件（见 `build_table`）；这里只补空态提示。
    if doctor.loading {
        body.push(Line::from(i18n::tr("panel-mcp-doctor-loading")).style(muted));
    } else if doctor.report.is_none() {
        body.push(Line::from(i18n::tr("panel-mcp-doctor-empty")).style(muted));
    } else if doctor.visible.is_empty() {
        body.push(Line::from(i18n::tr("panel-mcp-doctor-no-rows")).style(muted));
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
