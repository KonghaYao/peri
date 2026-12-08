//! Market 页签渲染。

use peri_theme::theme::ThemeDefinition;
use ratatui_kit::AnyElement;
use ratatui_kit::components::table::{
    HighlightSpacing, RenderTableRow, Table, TableBorderMode, TableCell, TableColumn, TableWrapMode,
};
use ratatui_kit::ratatui::layout::Constraint;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::text::Span;
use std::sync::Arc;

use super::state::{
    AddSourceField, MarketDetailAction, MarketFetchStatus, MarketListItem, MarketState,
};
use crate::i18n;

/// 列表页固定头部行数：页签、来源、搜索、空行（有下一页时显示翻页提示）。
pub(super) const HEADER_ROWS: usize = 4;
/// 底部固定行数：空行 + 提示。
pub(super) const FOOTER_ROWS: usize = 2;
/// 底部固定行数（带反馈）：空行 + 反馈 + 空行 + 提示。
pub(super) const FOOTER_ROWS_WITH_FEEDBACK: usize = 4;
/// Grid 表格在数据行之前占用的行数：上边框、表头、表头分隔线。
pub(super) const TABLE_ROWS_BEFORE_DATA: usize = 3;
/// Grid 表格在数据行之后占用的行数：下边框。
pub(super) const TABLE_ROWS_AFTER_DATA: usize = 1;

/// 序号列宽：容纳三位数行号。
const ROW_COL_WIDTH: u16 = 3;
/// 版本列宽：容纳常见的 `v1.2.3` 与短预发布后缀。
const VERSION_COL_WIDTH: u16 = 10;
/// 状态列宽：容纳目录生命周期最长的 `deprecated`。
const STATUS_COL_WIDTH: u16 = 10;

pub(crate) fn render_market(
    header: &mut Vec<Line<'static>>,
    body: &mut Vec<Line<'static>>,
    footer: &mut Vec<Line<'static>>,
    market: &MarketState,
    theme: &ThemeDefinition,
) {
    let muted = Style::new().fg(theme.semantic.text.muted);
    let primary = Style::new().fg(theme.semantic.text.primary);
    let dim = Style::new().fg(theme.semantic.text.dim);
    let warning = Style::new().fg(theme.semantic.status.warning);
    let error = Style::new().fg(theme.semantic.status.error);

    if let Some(detail) = market.detail.as_ref() {
        render_detail(body, detail, market.submitting, theme);
        if let Some(feedback) = market.feedback.as_ref() {
            footer.push(Line::from(""));
            footer.push(Line::from(feedback.clone()).style(warning));
        }
        return;
    }

    if let Some(draft) = market.add_source.as_ref() {
        header.push(Line::from(i18n::tr("panel-mcp-market-add-source-title")).style(primary));
        let alias_cursor = if draft.field == AddSourceField::Alias {
            "▌"
        } else {
            ""
        };
        header.push(Line::from(vec![
            Span::styled(i18n::tr("panel-mcp-market-add-source-alias"), muted),
            Span::styled(format!("{}{alias_cursor}", draft.alias), primary),
        ]));
        let url_cursor = if draft.field == AddSourceField::Url {
            "▌"
        } else {
            ""
        };
        header.push(Line::from(vec![
            Span::styled(i18n::tr("panel-mcp-market-add-source-url"), muted),
            Span::styled(format!("{}{url_cursor}", draft.url), primary),
        ]));
    } else {
        // 来源行
        let source_label = market
            .sources
            .get(market.source_index)
            .map(|(alias, url, disabled)| {
                let mark = if *disabled { " ✗" } else { "" };
                format!("{alias}{mark} · {url}")
            })
            .unwrap_or_else(|| market.source_alias.clone());
        header.push(Line::from(vec![
            Span::styled(i18n::tr("panel-mcp-market-source"), muted),
            Span::styled(source_label, primary),
        ]));

        // 搜索行
        let cursor = if market.search_focused { "▌" } else { "" };
        header.push(Line::from(vec![
            Span::styled(i18n::tr("panel-mcp-market-search"), muted),
            Span::styled(format!("{}{cursor}", market.editor.text), primary),
        ]));
        // 翻页提示固定在 header，不随列表滚动；没有下一页时留空。
        if market.next_cursor.is_some() {
            header.push(Line::from(i18n::tr("panel-mcp-market-more")).style(muted));
        } else {
            header.push(Line::from(""));
        }
    }

    match &market.status {
        MarketFetchStatus::Loading => {
            body.push(Line::from(i18n::tr("panel-mcp-market-loading")).style(muted));
        }
        MarketFetchStatus::Offline(message) => {
            body.push(Line::from(i18n::tr("panel-mcp-market-offline")).style(error));
            body.push(Line::from(message.clone()).style(dim));
        }
        MarketFetchStatus::RateLimited { retry_after } => {
            let text = match retry_after {
                Some(after) => i18n::tr_args(
                    "panel-mcp-market-rate-limited-after",
                    &[("after".into(), after.clone().into())],
                ),
                None => i18n::tr("panel-mcp-market-rate-limited"),
            };
            body.push(Line::from(text).style(warning));
        }
        MarketFetchStatus::Error(message) => {
            body.push(Line::from(message.clone()).style(error));
        }
        MarketFetchStatus::Idle if market.items.is_empty() && market.fetched_once => {
            body.push(Line::from(i18n::tr("panel-mcp-market-empty")).style(muted));
        }
        MarketFetchStatus::Idle if !market.fetched_once => {
            body.push(Line::from(i18n::tr("panel-mcp-market-press-to-browse")).style(muted));
        }
        // 有条目时正文由 `build_table` 接管。
        MarketFetchStatus::Idle => {}
    }

    if let Some(feedback) = market.feedback.as_ref() {
        footer.push(Line::from(""));
        footer.push(Line::from(feedback.clone()).style(warning));
    }

    footer.push(Line::from(""));
    let hint = if market.add_source.is_some() {
        i18n::tr("panel-mcp-market-add-source-hint")
    } else {
        i18n::tr("panel-mcp-market-hint")
    };
    footer.push(Line::from(hint).style(dim));
}

/// 表格列：序号定宽，名称与描述分走剩余宽度，版本/状态定宽。
fn table_columns() -> Vec<TableColumn> {
    vec![
        TableColumn::new(Line::from("#"), Constraint::Length(ROW_COL_WIDTH)),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-market-col-name")),
            Constraint::Fill(1),
        ),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-market-col-version")),
            Constraint::Length(VERSION_COL_WIDTH),
        ),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-market-col-description")),
            Constraint::Fill(2),
        ),
        TableColumn::new(
            Line::from(i18n::tr("panel-mcp-market-col-status")),
            Constraint::Length(STATUS_COL_WIDTH),
        ),
    ]
}

/// 目录列表的单行渲染：序号列标出选中，名称列用 ✅ 标记已安装。
fn market_renderer(
    market: &MarketState,
    theme: &ThemeDefinition,
) -> RenderTableRow<(usize, MarketListItem)> {
    let primary = Style::new().fg(theme.semantic.text.primary);
    let title = Style::new().fg(theme.component.panel.title).bold();
    let muted = Style::new().fg(theme.semantic.text.muted);
    let dim = Style::new().fg(theme.semantic.text.dim);
    let selected_name = market
        .items
        .get(market.selected)
        .map(|item| item.name.clone());
    Arc::new(move |(number, item): &(usize, MarketListItem), _: bool| {
        let selected = selected_name.as_deref() == Some(item.name.as_str());
        let number_style = if selected { title } else { muted };
        let name_style = if selected { title } else { primary };
        let display = item.title.clone().unwrap_or_else(|| item.name.clone());
        let installed_mark = if item.installed_local.is_some() {
            "✅ "
        } else {
            "   "
        };
        let status = item.status.clone().unwrap_or_default();
        let description = item
            .description
            .clone()
            .unwrap_or_default()
            .replace('\n', " ");
        vec![
            TableCell::new(Line::from(Span::styled(number.to_string(), number_style))),
            TableCell::new(Line::from(vec![
                Span::styled(installed_mark, primary),
                Span::styled(display, name_style),
            ])),
            TableCell::new(Line::from(Span::styled(
                format!("v{}", item.version),
                muted,
            ))),
            TableCell::new(Line::from(Span::styled(description, dim))),
            TableCell::new(Line::from(Span::styled(status, muted))),
        ]
    })
}

/// 目录表格及其占用的 body 行数：高度与元素同源，滚动和命中都按这份高度算。
pub(crate) struct MarketTable {
    pub element: AnyElement<'static>,
    pub height: u16,
}

/// 目录列表渲染成真正的 Table；加载中/错误/空列表/详情仍由文本绘制。
pub(crate) fn build_table(market: &MarketState, theme: &ThemeDefinition) -> Option<MarketTable> {
    if market.detail.is_some()
        || !matches!(market.status, MarketFetchStatus::Idle)
        || market.items.is_empty()
    {
        return None;
    }
    let row_count = u16::try_from(market.items.len()).unwrap_or(u16::MAX);
    let height = row_count
        .saturating_add(TABLE_ROWS_BEFORE_DATA as u16)
        .saturating_add(TABLE_ROWS_AFTER_DATA as u16);
    let border_style = Style::new().fg(theme.semantic.border.dim);
    let header_style = Style::new().fg(theme.semantic.text.dim);
    let rows: Vec<(usize, MarketListItem)> = market
        .items
        .iter()
        .cloned()
        .enumerate()
        .map(|(index, item)| (index + 1, item))
        .collect();
    let element = ratatui_kit::element!(
        Table<(usize, MarketListItem)>(
            columns: table_columns(),
            rows: rows,
            render_row: Some(market_renderer(market, theme)),
            active: false,
            // ratatui-kit 0.12 的 Table 会压平单元格内 Span 样式，选中态只能走行高亮。
            default_index: market.selected,
            width: Constraint::Fill(1),
            height: Constraint::Length(height),
            highlight_symbol: None,
            highlight_spacing: HighlightSpacing::Never,
            border_mode: TableBorderMode::Grid,
            border_style: Some(border_style),
            header_style: Some(header_style),
            wrap_mode: TableWrapMode::Truncate,
            cell_padding: 0u16,
            header_separator: true,
            row_separator: false,
        )
    )
    .into_any();
    Some(MarketTable { element, height })
}

// 详情行按「有 x_registry → inputs 非空」两层守卫书写，保持字段归属一目了然。
#[allow(clippy::collapsible_if)]
fn render_detail(
    lines: &mut Vec<Line<'static>>,
    detail: &super::state::MarketDetail,
    submitting: bool,
    theme: &ThemeDefinition,
) {
    let muted = Style::new().fg(theme.semantic.text.muted);
    let primary = Style::new().fg(theme.semantic.text.primary);
    let title = Style::new().fg(theme.component.panel.title).bold();
    let dim = Style::new().fg(theme.semantic.text.dim);
    let warning = Style::new().fg(theme.semantic.status.warning);
    let error = Style::new().fg(theme.semantic.status.error);

    lines.push(Line::from(Span::styled(detail.name.clone(), title)));
    lines.push(Line::from(vec![
        Span::styled(format!("v{}  ", detail.version), muted),
        Span::styled(
            detail
                .status
                .clone()
                .unwrap_or_else(|| i18n::tr("panel-mcp-market-status-unknown")),
            dim,
        ),
    ]));
    if let Some(description) = detail.description.as_ref() {
        lines.push(Line::from(description.clone()).style(primary));
    }
    lines.push(Line::from(""));

    lines.push(Line::from(vec![
        Span::styled(i18n::tr("panel-mcp-market-local-name"), muted),
        Span::styled(detail.local_name.clone(), primary),
    ]));

    match &detail.plan {
        Ok(plan) => {
            if let Some(command) = plan.config.command.as_ref() {
                let args = plan
                    .config
                    .args
                    .as_ref()
                    .map(|args| args.join(" "))
                    .unwrap_or_default();
                lines.push(Line::from(vec![
                    Span::styled(i18n::tr("panel-mcp-market-command"), muted),
                    Span::styled(format!("{command} {args}"), dim),
                ]));
            }
            if let Some(url) = plan.config.url.as_ref() {
                lines.push(Line::from(vec![
                    Span::styled(i18n::tr("panel-mcp-market-url"), muted),
                    Span::styled(url.clone(), dim),
                ]));
            }
            if let Some(x) = plan.config.x_registry.as_ref() {
                if !x.inputs.is_empty() {
                    let deps: Vec<_> = x
                        .inputs
                        .iter()
                        .map(|input| {
                            let req = if input.required { "*" } else { "" };
                            format!("{}{req}", input.env)
                        })
                        .collect();
                    lines.push(Line::from(vec![
                        Span::styled(i18n::tr("panel-mcp-market-deps"), muted),
                        Span::styled(deps.join(", "), warning),
                    ]));
                }
            }
            if plan.lifecycle.is_deprecated() {
                lines.push(Line::from(i18n::tr("panel-mcp-market-deprecated")).style(warning));
            }
        }
        Err(message) => {
            lines.push(Line::from(i18n::tr("panel-mcp-market-not-installable")).style(error));
            lines.push(Line::from(message.clone()).style(dim));
        }
    }

    if let Some(reason) = detail.not_installable.as_ref() {
        lines.push(Line::from(reason.clone()).style(error));
    }
    if let Some(local) = detail.already_installed_as.as_ref() {
        lines.push(
            Line::from(i18n::tr_args(
                "panel-mcp-market-installed-as",
                &[("name".into(), local.clone().into())],
            ))
            .style(warning),
        );
    }

    lines.push(Line::from(""));
    for (i, action) in MarketDetailAction::ALL.iter().enumerate() {
        let selected = i == detail.action;
        let cursor = if selected { ">" } else { " " };
        let style = if selected { title } else { primary };
        let disabled = matches!(action, MarketDetailAction::Install)
            && (detail.plan.is_err()
                || detail.not_installable.is_some()
                || detail.already_installed_as.is_some()
                || submitting);
        let label = if submitting && matches!(action, MarketDetailAction::Install) {
            i18n::tr("panel-mcp-market-installing")
        } else {
            action.label()
        };
        let style = if disabled { muted } else { style };
        lines.push(Line::from(vec![
            Span::styled(format!("{cursor} "), title),
            Span::styled(label, style),
        ]));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(i18n::tr("panel-mcp-market-detail-hint")).style(dim));
}
