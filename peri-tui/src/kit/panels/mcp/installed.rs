//! Installed 页签将服务器和技能快照映射为七列表格。

use std::collections::HashMap;
use std::sync::Arc;

use peri_theme::theme::ThemeDefinition;
use peri_tui_components::table::Grid;
use ratatui_kit::components::table::{RenderTableRow, TableCell, TableColumn};
use ratatui_kit::ratatui::layout::Constraint;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::text::{Line, Span};

use super::detail::{SkillEntry, derive_status_style};
use super::mcp_panel::server_domain_key;
use crate::i18n;
use crate::kit::atoms::McpServerSummary;

/// 固定 header 行数：页签栏、池摘要、空行。
pub(super) const HEADER_ROWS: usize = 3;
/// 固定 footer 行数：空行、提示；错误投影存在时另加 1 行。
pub(super) const FOOTER_ROWS: usize = 2;

/// 序号列宽：容纳三位数行号。
const ROW_COL_WIDTH: u16 = 3;
/// 传输列宽：容纳 `builtin` / `streamable-http` 一类标签。
const TRANSPORT_COL_WIDTH: u16 = 12;
/// 工具数 / 技能数列宽：容纳四位数计数与英文复数表头。
const COUNT_COL_WIDTH: u16 = 6;
/// 版本列宽：容纳常见的 `v1.2.3` 与短预发布后缀。
const VERSION_COL_WIDTH: u16 = 10;
/// 状态列宽：容纳英文 `status` 表头；内容只显示状态 emoji。
const STATUS_COL_WIDTH: u16 = 6;

/// 表格行模型：序号 + server 快照 + 已注入技能数。
#[derive(Clone)]
struct InstalledRow {
    number: usize,
    server: McpServerSummary,
    skills: usize,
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
                status_icon,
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
) -> Option<Grid> {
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
    Some(Grid::new(
        table_columns(),
        rows,
        installed_renderer(theme),
        Some(selected),
        theme,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kit::atoms::McpServerSummary;
    use peri_theme::builtin::dark_theme;
    use ratatui::layout::Rect;
    use ratatui_kit::components::scroll_view::ScrollViewState;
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
            "✅",
            "beta [needs auth]",
            "http",
            "❌",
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
            vec!["", "1", "alpha", "stdio", "12", "3", "v1.2.3", "✅", ""],
            "alpha 行内容：\n{alpha_row}"
        );
        let beta_row = text
            .lines()
            .find(|line| line.contains("beta"))
            .expect("beta 行");
        assert_eq!(
            beta_row.split('│').map(str::trim).collect::<Vec<_>>(),
            vec!["", "2", "beta [needs auth]", "http", "0", "0", "", "❌", ""],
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
    fn installed_grid_keeps_hits_and_keyboard_scrolling_aligned() {
        let body = Grid::body(AREA, HEADER_ROWS, FOOTER_ROWS);
        assert_eq!(body.height, 11);
        assert_eq!(Grid::item_at(body.y + 3, body, 0, 10), Some(0));
        assert_eq!(Grid::item_at(body.y, body, 4, 10), Some(1));
        let mut state = ScrollViewState::default();
        Grid::reveal(&mut state, 19, 20, body);
        assert_eq!(
            Grid::item_at(body.bottom() - 1, body, state.offset().y.into(), 20),
            Some(19)
        );
    }
}
