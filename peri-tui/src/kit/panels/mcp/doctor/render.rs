//! Doctor 页签渲染。

use peri_middlewares::mcp::{DiagnosticScope, DiagnosticStatus};
use peri_theme::theme::ThemeDefinition;
use peri_tui_components::list::ListRowStyles;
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
/// 传输列标签最长 `unknown`，en 表头 `transport` 更宽。
const TRANSPORT_LABEL_WIDTH: usize = 7;

/// 传输列按当前语言表头与最长标签收紧，避免给短标签留出整段空白。
fn transport_col_width() -> u16 {
    let header = UnicodeWidthStr::width(i18n::tr("panel-mcp-doctor-col-transport").as_str());
    header.max(TRANSPORT_LABEL_WIDTH) as u16
}

/// 状态列按当前语言收紧：zh 的「状态」只需 4 格，en 的 `status` 需要 6 格。
fn status_col_width() -> u16 {
    let header = UnicodeWidthStr::width(i18n::tr("panel-mcp-doctor-col-status").as_str());
    header.max(STATUS_CELL_WIDTH + 1) as u16
}

/// 类型列按当前语言的最长标签收紧，避免固定宽度留下大片空白。
fn scope_col_width() -> u16 {
    let header = UnicodeWidthStr::width(i18n::tr("panel-mcp-doctor-col-scope").as_str());
    let longest = [
        DiagnosticScope::Global,
        DiagnosticScope::Project,
        DiagnosticScope::Plugin,
        DiagnosticScope::Builtin,
        DiagnosticScope::Acp,
        DiagnosticScope::WorkspaceRemote,
        DiagnosticScope::Unknown,
    ]
    .into_iter()
    .map(|scope| UnicodeWidthStr::width(scope_label(Some(scope)).as_str()))
    .max()
    .unwrap_or_default();
    header.max(longest).max(2) as u16
}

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

/// 表格列：状态/类型/传输定宽，实例与结论分走剩余宽度。
fn table_columns() -> Vec<TableColumn> {
    vec![
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-doctor-col-status")),
            Constraint::Length(status_col_width()),
        )
        .alignment(TableCellAlignment::Center),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-doctor-col-instance")),
            Constraint::Fill(1),
        ),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-doctor-col-scope")),
            Constraint::Length(scope_col_width()),
        ),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-doctor-col-transport")),
            Constraint::Length(transport_col_width()),
        ),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-doctor-col-result")),
            Constraint::Fill(2),
        ),
    ]
}

/// 实例列只在根行显示：子行已经由缩进归属父实例，重复实例名只会淹没有效信息。
fn instance_cell(row: &VisibleRow) -> String {
    if row.depth == 0 {
        row.instance.clone().unwrap_or_default()
    } else {
        String::new()
    }
}

fn scope_label(scope: Option<DiagnosticScope>) -> String {
    match scope {
        Some(DiagnosticScope::Global) => i18n::tr("panel-mcp-doctor-scope-global"),
        Some(DiagnosticScope::Project) => i18n::tr("panel-mcp-doctor-scope-project"),
        Some(DiagnosticScope::Plugin) => i18n::tr("panel-mcp-doctor-scope-plugin"),
        Some(DiagnosticScope::Builtin) => i18n::tr("panel-mcp-doctor-scope-builtin"),
        Some(DiagnosticScope::Acp) => i18n::tr("panel-mcp-doctor-scope-acp"),
        Some(DiagnosticScope::WorkspaceRemote) => i18n::tr("panel-mcp-doctor-scope-remote"),
        Some(DiagnosticScope::Unknown) => i18n::tr("panel-mcp-doctor-scope-unknown"),
        None => String::new(),
    }
}

/// 表格行渲染：第一列光标 + 状态 emoji，第二列树缩进 + 名称。
fn table_renderer(doctor: &DoctorState, theme: &ThemeDefinition) -> RenderTableRow<VisibleRow> {
    let rows = ListRowStyles::panel(theme);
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
        let visual = rows.row(selected_id.as_deref() == Some(row.id.as_str()));
        let status_style = match row.status {
            DiagnosticStatus::Pass => success,
            DiagnosticStatus::Warn => warning,
            DiagnosticStatus::Fail => error,
            DiagnosticStatus::Unknown | DiagnosticStatus::Skip => muted,
        };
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
        let instance = instance_cell(row);
        let (scope, transport) = if row.depth == 0 {
            (
                scope_label(row.scope),
                row.transport.clone().unwrap_or_default(),
            )
        } else {
            (String::new(), String::new())
        };
        vec![
            // Table flattens a cell to its first span's style, even when it fits.
            TableCell::new(Line::from(Span::styled(
                format!(
                    "{}{}",
                    visual.marker(),
                    status_cell(row.status, row.blocking)
                ),
                status_style,
            )))
            .alignment(TableCellAlignment::Center),
            TableCell::new(Line::from(Span::styled(instance, visual.label))),
            TableCell::new(Line::from(Span::styled(scope, muted))),
            TableCell::new(Line::from(Span::styled(transport, muted))),
            TableCell::new(Line::from(Span::styled(
                format!("{indent}{marker} {}", row.message),
                visual.label,
            ))),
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
            // 已用 Grid 竖线分列，零内边距把宽度留给结论列，80 列终端才放得下完整诊断信息。
            cell_padding: 0u16,
            header_separator: true,
            row_separator: false,
        )
    )
    .into_any();
    Some(DoctorTable { element, height })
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
            scope: Some(DiagnosticScope::Project),
            transport: Some("stdio".into()),
            depth,
            message: message.into(),
            status: DiagnosticStatus::Pass,
            blocking: false,
            has_children: depth == 0,
        }
    }

    #[test]
    fn instance_only_renders_on_root_rows() {
        let alpha = row(0, Some("alpha"), "dependencies ok (static)");
        let beta = row(0, Some("beta"), "dependencies ok (static)");
        assert_eq!(instance_cell(&alpha), "alpha");
        assert_eq!(instance_cell(&beta), "beta");
        // 子行已由缩进归属父实例，不再重复实例名。
        let child = row(1, Some("alpha"), "env.TOKEN is set");
        assert_eq!(instance_cell(&child), "");
    }

    #[test]
    fn scope_labels_map_to_display_text() {
        assert_eq!(
            scope_label(Some(DiagnosticScope::Project)),
            i18n::tr("panel-mcp-doctor-scope-project")
        );
        assert_eq!(scope_label(None), "");
    }

    #[test]
    fn selected_failure_keeps_its_status_color_and_selection_marker() {
        let theme = peri_theme::builtin::light_theme();
        let failed = VisibleRow {
            status: DiagnosticStatus::Fail,
            blocking: true,
            ..row(0, Some("alpha"), "unavailable")
        };
        let doctor = DoctorState {
            visible: vec![failed.clone()],
            ..Default::default()
        };
        let cells = table_renderer(&doctor, &theme)(&failed, false);
        let status = &cells[0].line;
        assert_eq!(
            status.to_string(),
            format!(">{}", status_cell(DiagnosticStatus::Fail, true))
        );
        assert_eq!(status.spans[0].style.fg, Some(theme.semantic.status.error));
        assert_eq!(
            cells[1].line.spans[0].style.fg,
            Some(theme.component.panel.row_selected)
        );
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
