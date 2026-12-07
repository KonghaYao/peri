//! Installed 页签：服务器列表表格（构建、渲染与命中几何）。
//!
//! 从 `mcp_panel.rs` 拆出：表格高度、鼠标行换算与选中行滚动共用这里的常量，
//! 面板只做接线。空列表仍由面板的文本空态渲染，不经过本模块。

use std::collections::HashMap;
use std::sync::Arc;

use peri_theme::theme::ThemeDefinition;
use ratatui_kit::AnyElement;
use ratatui_kit::components::scroll_view::ScrollViewState;
use ratatui_kit::components::table::{
    HighlightSpacing, RenderTableRow, Table, TableBorderMode, TableCell, TableColumn, TableWrapMode,
};
use ratatui_kit::ratatui::layout::{Constraint, Rect};
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::text::{Line, Span};

use super::detail::{SkillEntry, derive_status_style};
use super::mcp_panel::server_domain_key;
use crate::i18n;
use crate::kit::atoms::McpServerSummary;
use crate::kit::panels::shared::scroll::keep_row_visible;

/// 固定 header 行数：页签栏、池摘要、空行。
pub(super) const HEADER_ROWS: usize = 3;
/// 固定 footer 行数：空行、提示；错误投影存在时另加 1 行。
pub(super) const FOOTER_ROWS: usize = 2;
/// 表格在数据行之前占用的行数：上边框、表头、表头分隔线。
pub(super) const TABLE_ROWS_BEFORE_DATA: usize = 3;
/// 表格在数据行之后占用的行数：下边框。
pub(super) const TABLE_ROWS_AFTER_DATA: usize = 1;

/// 序号列宽：容纳三位数行号。
const ROW_COL_WIDTH: u16 = 3;
/// 传输列宽：容纳 `builtin` / `streamable-http` 一类标签。
const TRANSPORT_COL_WIDTH: u16 = 12;
/// 工具数 / 技能数列宽：容纳四位数计数与英文复数表头。
const COUNT_COL_WIDTH: u16 = 6;
/// 版本列宽：容纳常见的 `v1.2.3` 与短预发布后缀。
const VERSION_COL_WIDTH: u16 = 10;
/// 状态列宽：图标 + 空格 + 最长的 `uninitialized`。
const STATUS_COL_WIDTH: u16 = 16;

/// 表格行模型：序号 + server 快照 + 已注入技能数。
#[derive(Clone)]
struct InstalledRow {
    number: usize,
    server: McpServerSummary,
    skills: usize,
}

/// 列表表格及其占用的 body 行数：高度与元素同源，滚动和命中都按这份高度算。
pub(super) struct InstalledTable {
    pub element: AnyElement<'static>,
    pub height: u16,
}

/// 表格列：序号/名称/传输/工具/技能/版本/状态，状态固定在最后一列。
fn table_columns() -> Vec<TableColumn> {
    vec![
        TableColumn::new(Line::from("#"), Constraint::Length(ROW_COL_WIDTH)),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-installed-col-name")),
            Constraint::Fill(1),
        ),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-installed-col-transport")),
            Constraint::Length(TRANSPORT_COL_WIDTH),
        ),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-installed-col-tools")),
            Constraint::Length(COUNT_COL_WIDTH),
        ),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-installed-col-skills")),
            Constraint::Length(COUNT_COL_WIDTH),
        ),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-installed-col-version")),
            Constraint::Length(VERSION_COL_WIDTH),
        ),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-installed-col-status")),
            Constraint::Length(STATUS_COL_WIDTH),
        ),
    ]
}

/// 单行渲染：每格只用一个 Span（Table 会压平多 Span 样式）；待授权徽标并入名称。
fn installed_renderer(theme: &ThemeDefinition) -> RenderTableRow<InstalledRow> {
    let primary = Style::new().fg(theme.semantic.text.primary);
    let muted = Style::new().fg(theme.semantic.text.muted);
    Arc::new(move |row: &InstalledRow, _: bool| {
        let server = &row.server;
        let (status_icon, status_color) = derive_status_style(&server.status);
        let mut name = server.name.clone();
        if server.needs_auth {
            name.push(' ');
            name.push_str(&i18n::tr("panel-mcp-needs-auth"));
        }
        let version = server
            .version
            .as_ref()
            .map(|version| format!("v{version}"))
            .unwrap_or_default();
        vec![
            TableCell::new(Line::from(Span::styled(row.number.to_string(), muted))),
            TableCell::new(Line::from(Span::styled(name, primary))),
            TableCell::new(Line::from(Span::styled(server.transport.clone(), muted))),
            TableCell::new(Line::from(Span::styled(
                server.tools_count.to_string(),
                muted,
            ))),
            TableCell::new(Line::from(Span::styled(row.skills.to_string(), muted))),
            TableCell::new(Line::from(Span::styled(version, muted))),
            TableCell::new(Line::from(Span::styled(
                format!("{status_icon} {}", server.status),
                Style::new().fg(status_color),
            ))),
        ]
    })
}

/// 已安装列表渲染成真正的 Table；空列表返回 `None`（面板继续用文本空态）。
pub(super) fn build_table(
    servers: &[McpServerSummary],
    skills_by_server: &HashMap<String, Vec<SkillEntry>>,
    selected: usize,
    theme: &ThemeDefinition,
) -> Option<InstalledTable> {
    if servers.is_empty() {
        return None;
    }
    let rows: Vec<InstalledRow> = servers
        .iter()
        .enumerate()
        .map(|(index, server)| InstalledRow {
            number: index + 1,
            server: server.clone(),
            skills: skills_by_server
                .get(&server_domain_key(&server.name))
                .map_or(0, Vec::len),
        })
        .collect();
    let height = u16::try_from(rows.len())
        .unwrap_or(u16::MAX)
        .saturating_add(TABLE_ROWS_BEFORE_DATA as u16)
        .saturating_add(TABLE_ROWS_AFTER_DATA as u16);
    let element = ratatui_kit::element!(
        Table<InstalledRow>(
            columns: table_columns(),
            rows: rows,
            render_row: Some(installed_renderer(theme)),
            active: false,
            // ratatui-kit 0.12 的 Table 会压平单元格内 Span 样式，选中态只能走行高亮。
            default_index: selected,
            width: Constraint::Fill(1),
            height: Constraint::Length(height),
            highlight_symbol: None,
            highlight_spacing: HighlightSpacing::Never,
            border_mode: TableBorderMode::Grid,
            border_style: Some(Style::new().fg(theme.semantic.border.dim)),
            header_style: Some(Style::new().fg(theme.semantic.text.dim)),
            wrap_mode: TableWrapMode::Truncate,
            cell_padding: 0u16,
            header_separator: true,
            row_separator: false,
        )
    )
    .into_any();
    Some(InstalledTable { element, height })
}

/// body 视口行数：内容区扣除上下边框、固定 header 与 footer。
pub(super) fn body_viewport(area: Rect, footer_rows: usize) -> usize {
    usize::from(area.height)
        .saturating_sub(2)
        .saturating_sub(HEADER_ROWS)
        .saturating_sub(footer_rows)
}

/// 列表 footer 行数：错误投影在提示下方另占一行。
pub(super) fn footer_rows(has_projection_error: bool) -> usize {
    FOOTER_ROWS + usize::from(has_projection_error)
}

/// 鼠标屏幕行 → server 索引。
///
/// header/footer 固定在 ScrollView 之外，不参与命中；`scroll_start` 是 body 内的
/// 行偏移，与渲染同源，滚动后点击不会错位。表格前缀（边框/表头/分隔线）不可点。
pub(super) fn item_at(
    mouse_row: u16,
    area: Rect,
    scroll_start: usize,
    viewport: usize,
    item_count: usize,
) -> Option<usize> {
    let content_row = mouse_row.saturating_sub(area.y).saturating_sub(1) as usize;
    let in_body = content_row.checked_sub(HEADER_ROWS)?;
    if in_body >= viewport {
        return None;
    }
    let row_in_body = scroll_start.checked_add(in_body)?;
    let item = row_in_body.checked_sub(TABLE_ROWS_BEFORE_DATA)?;
    (item < item_count).then_some(item)
}

/// 键盘移动 / 详情返回后把选中行带回视口；偏移按表格前缀行数换算，与渲染同源。
pub(super) fn sync_scroll(
    state: &mut ScrollViewState,
    selected: usize,
    count: usize,
    viewport: usize,
) {
    keep_row_visible(
        state,
        selected,
        count,
        viewport,
        TABLE_ROWS_BEFORE_DATA,
        TABLE_ROWS_AFTER_DATA,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::atoms::McpServerSummary;
    use peri_theme::builtin::dark_theme;
    use ratatui_kit::ratatui::buffer::Buffer;
    use ratatui_kit::ratatui::style::Color;
    use ratatui_kit::test_util::render_frame;

    const AREA: Rect = Rect {
        x: 0,
        y: 5,
        width: 60,
        height: 18,
    };

    fn buffer_text(buf: &Buffer) -> String {
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn rich_servers() -> Vec<McpServerSummary> {
        vec![
            McpServerSummary {
                name: "alpha".into(),
                transport: "stdio".into(),
                tools_count: 12,
                version: Some("1.2.3".into()),
                status: "connected".into(),
                ..McpServerSummary::default()
            },
            McpServerSummary {
                name: "beta".into(),
                transport: "http".into(),
                tools_count: 0,
                version: None,
                status: "failed".into(),
                needs_auth: true,
                ..McpServerSummary::default()
            },
        ]
    }

    fn skills() -> HashMap<String, Vec<SkillEntry>> {
        let mut map = HashMap::new();
        map.insert(
            "alpha".into(),
            vec![
                SkillEntry {
                    name: "alpha:one".into(),
                    description: String::new(),
                },
                SkillEntry {
                    name: "alpha:two".into(),
                    description: String::new(),
                },
                SkillEntry {
                    name: "alpha:three".into(),
                    description: String::new(),
                },
            ],
        );
        map
    }

    /// 80 列：表格有完整边框、7 个表头同处一行且收在右边框；行内容齐全，
    /// 待授权徽标可见；选中行靠行背景高亮，不用文本光标。
    #[test]
    fn table_renders_seven_columns_and_rows_at_eighty_columns() {
        let table = build_table(&rich_servers(), &skills(), 0, &dark_theme()).expect("非空列表");
        assert_eq!(table.height, 2 + 4);
        let buf = render_frame(table.element, 80, table.height);
        let text = buffer_text(&buf);

        for glyph in ['┌', '┬', '┐', '├', '┼', '┤', '└', '┴', '┘', '│'] {
            assert!(text.contains(glyph), "表格缺边框 {glyph}：\n{text}");
        }
        let header_line = text
            .lines()
            .find(|line| {
                [
                    "#",
                    "name",
                    "transport",
                    "tools",
                    "skills",
                    "version",
                    "status",
                ]
                .iter()
                .all(|header| line.contains(header))
            })
            .unwrap_or_else(|| panic!("7 个表头必须同处一行：\n{text}"));
        assert!(
            header_line.trim_end().ends_with('│'),
            "表头行必须收在右边框且不溢出：\n{text}"
        );

        for cell in [
            "alpha",
            "stdio",
            "12",
            "v1.2.3",
            "✔ connected",
            "beta [needs auth]",
            "http",
            "✗ failed",
        ] {
            assert!(text.contains(cell), "表格须渲染 {cell}：\n{text}");
        }
        // 每台 server 一行：序号/名称/传输/工具/技能/版本/状态各成一列。
        let alpha_row = text
            .lines()
            .find(|line| line.contains("alpha"))
            .expect("alpha 行");
        assert_eq!(
            alpha_row.split('│').map(str::trim).collect::<Vec<_>>(),
            vec![
                "",
                "1",
                "alpha",
                "stdio",
                "12",
                "3",
                "v1.2.3",
                "✔ connected",
                ""
            ],
            "alpha 行内容：\n{alpha_row}"
        );
        let beta_row = text
            .lines()
            .find(|line| line.contains("beta"))
            .expect("beta 行");
        assert_eq!(
            beta_row.split('│').map(str::trim).collect::<Vec<_>>(),
            vec![
                "",
                "2",
                "beta [needs auth]",
                "http",
                "0",
                "0",
                "",
                "✗ failed",
                ""
            ],
            "beta 行内容：\n{beta_row}"
        );
        assert!(
            !text.contains('>') && !text.contains('▶'),
            "选中态不得用文本光标：\n{text}"
        );

        let alpha_y = text
            .lines()
            .position(|line| line.contains("alpha"))
            .expect("alpha 行") as u16;
        let alpha_x = (0..buf.area.width)
            .find(|&x| buf[(x, alpha_y)].symbol() == "a")
            .expect("alpha 单元格");
        assert_ne!(
            buf[(alpha_x, alpha_y)].bg,
            Color::Reset,
            "选中行必须有背景高亮：\n{text}"
        );
    }

    #[test]
    fn item_at_accounts_for_table_prefix_and_scroll() {
        let viewport = body_viewport(AREA, FOOTER_ROWS);
        assert_eq!(viewport, 11);
        // 第一条数据行在上边框 + 表头 + 表头分隔线之后。
        let first_data_row = AREA.y + 1 + HEADER_ROWS as u16 + TABLE_ROWS_BEFORE_DATA as u16;
        assert_eq!(item_at(first_data_row, AREA, 0, viewport, 10), Some(0));
        assert_eq!(item_at(first_data_row + 1, AREA, 0, viewport, 10), Some(1));
        // 前缀 4 行滚出视口后，视口首行对应表格第 4 行（item 1）。
        assert_eq!(
            item_at(AREA.y + 1 + HEADER_ROWS as u16, AREA, 4, viewport, 10),
            Some(1)
        );
        // 表格前缀（上边框/表头/分隔线）与 footer 之外的区域不可点。
        for visual in 0..(HEADER_ROWS + TABLE_ROWS_BEFORE_DATA) {
            let row = AREA.y + 1 + visual as u16;
            assert_eq!(item_at(row, AREA, 0, viewport, 10), None);
        }
        assert_eq!(
            item_at(
                AREA.y + 1 + (HEADER_ROWS + viewport) as u16,
                AREA,
                0,
                viewport,
                10
            ),
            None
        );
        // 最后一项之后的下边框与越界滚动偏移都不命中。
        assert_eq!(item_at(first_data_row + 2, AREA, 0, viewport, 2), None);
        assert_eq!(
            item_at(AREA.y + 1 + HEADER_ROWS as u16, AREA, 100, viewport, 2),
            None
        );
    }

    #[test]
    fn sync_scroll_keeps_selected_row_visible() {
        let mut state = ScrollViewState::default();
        sync_scroll(&mut state, 4, 20, 5);
        // 选中数据行在内容第 7 行；视口 5 行时起点 3，可见 3..8。
        assert_eq!(state.offset().y, 3);
        sync_scroll(&mut state, 19, 20, 5);
        // 末尾不能滚过 (20 + 4) - 5 = 19，且选中行仍在视口内。
        assert_eq!(state.offset().y, 18);
        sync_scroll(&mut state, 0, 20, 5);
        // 向上移动：选中行贴到视口首行。
        assert_eq!(state.offset().y, 3);
        let mut fresh = ScrollViewState::default();
        sync_scroll(&mut fresh, 0, 20, 5);
        assert_eq!(fresh.offset().y, 0, "首行无需滚动");
    }
}
