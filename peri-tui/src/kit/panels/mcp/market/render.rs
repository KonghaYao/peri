//! Market 页签渲染。

use peri_theme::theme::ThemeDefinition;
use peri_tui_components::list::ListRowStyles;
use peri_tui_components::table::Grid;
use ratatui_kit::components::table::{RenderTableRow, TableCell, TableColumn};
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
pub(super) const ALIAS_LABEL: &str = "panel-mcp-market-add-source-alias";
pub(super) const URL_LABEL: &str = "panel-mcp-market-add-source-url";
pub(super) const SEARCH_LABEL: &str = "panel-mcp-market-search";
/// 底部固定行数：空行 + 提示。
pub(super) const FOOTER_ROWS: usize = 2;
/// 底部固定行数（带反馈）：空行 + 反馈 + 空行 + 提示。
pub(super) const FOOTER_ROWS_WITH_FEEDBACK: usize = 4;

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
    width: u16,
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
        header.push(draft.alias.line(
            Span::styled(i18n::tr(ALIAS_LABEL), muted),
            width,
            theme,
            draft.field == AddSourceField::Alias,
            "",
        ));
        header.push(draft.url.line(
            Span::styled(i18n::tr(URL_LABEL), muted),
            width,
            theme,
            draft.field == AddSourceField::Url,
            "",
        ));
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
        header.push(market.editor.line(
            Span::styled(i18n::tr(SEARCH_LABEL), muted),
            width,
            theme,
            market.search_focused,
            "",
        ));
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
fn market_renderer(theme: &ThemeDefinition) -> RenderTableRow<(usize, MarketListItem)> {
    let rows = ListRowStyles::panel(theme);
    let muted = Style::new().fg(theme.semantic.text.muted);
    let dim = Style::new().fg(theme.semantic.text.dim);
    Arc::new(move |(number, item): &(usize, MarketListItem), selected| {
        let row = rows.row(selected);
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
            TableCell::new(Line::from(Span::styled(number.to_string(), row.detail))),
            TableCell::new(Line::from(Span::styled(
                format!("{installed_mark}{display}"),
                row.label,
            ))),
            TableCell::new(Line::from(Span::styled(
                format!("v{}", item.version),
                muted,
            ))),
            TableCell::new(Line::from(Span::styled(description, dim))),
            TableCell::new(Line::from(Span::styled(status, muted))),
        ]
    })
}

pub(super) fn shows_table(market: &MarketState) -> bool {
    market.detail.is_none()
        && matches!(market.status, MarketFetchStatus::Idle)
        && !market.items.is_empty()
}

/// 目录列表渲染成真正的 Table；加载中/错误/空列表/详情仍由文本绘制。
pub(crate) fn build_table(market: &MarketState, theme: &ThemeDefinition) -> Option<Grid> {
    if !shows_table(market) {
        return None;
    }
    let rows: Vec<(usize, MarketListItem)> = market
        .items
        .iter()
        .cloned()
        .enumerate()
        .map(|(index, item)| (index + 1, item))
        .collect();
    Some(Grid::new(
        table_columns(),
        rows,
        market_renderer(theme),
        Some(market.selected),
        theme,
    ))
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
    let rows = ListRowStyles::panel(theme);
    for (i, action) in MarketDetailAction::ALL.iter().enumerate() {
        let row = rows.row(i == detail.action);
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
        let style = if disabled { muted } else { row.label };
        lines.push(Line::from(vec![
            row.compact_prefix(),
            Span::styled(label, style),
        ]));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(i18n::tr("panel-mcp-market-detail-hint")).style(dim));
}
