//! Market 页签渲染。

use peri_theme::theme::ThemeDefinition;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::text::Span;

use super::state::{MarketDetailAction, MarketFetchStatus, MarketState};
use crate::i18n;

/// 列表页固定头部行数：页签、来源、搜索、空行。
pub(super) const HEADER_ROWS: usize = 4;
/// 底部固定行数：空行 + 提示。
pub(super) const FOOTER_ROWS: usize = 2;
/// 底部固定行数（带反馈）：空行 + 反馈 + 空行 + 提示。
pub(super) const FOOTER_ROWS_WITH_FEEDBACK: usize = 4;
/// 每个市场条目的渲染行数。
pub(super) const ITEM_ROWS: usize = 2;

pub(crate) fn render_market(
    header: &mut Vec<Line<'static>>,
    body: &mut Vec<Line<'static>>,
    footer: &mut Vec<Line<'static>>,
    market: &MarketState,
    theme: &ThemeDefinition,
) {
    let muted = Style::new().fg(theme.semantic.text.muted);
    let primary = Style::new().fg(theme.semantic.text.primary);
    let title = Style::new().fg(theme.component.panel.title).bold();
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
    header.push(Line::from(""));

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
        MarketFetchStatus::Idle => {
            for (i, item) in market.items.iter().enumerate() {
                let selected = i == market.selected;
                let cursor = if selected { ">" } else { " " };
                let style = if selected { title } else { primary };
                let installed = item
                    .installed_local
                    .as_ref()
                    .map(|local| format!(" · {}", i18n::tr_args(
                        "panel-mcp-market-installed-as",
                        &[("name".into(), local.clone().into())],
                    )))
                    .unwrap_or_default();
                let display = item.title.clone().unwrap_or_else(|| item.name.clone());
                body.push(Line::from(vec![
                    Span::styled(format!(" {cursor} "), title),
                    Span::styled(display, style),
                    Span::styled(format!("  v{}", item.version), dim),
                    Span::styled(installed, warning),
                ]));
                if let Some(description) = item.description.as_ref() {
                    let clipped: String = description.chars().take(72).collect();
                    body.push(Line::from(format!("     {clipped}")).style(dim));
                } else {
                    body.push(Line::from(""));
                }
            }
            if market.next_cursor.is_some() {
                body.push(Line::from(i18n::tr("panel-mcp-market-more")).style(muted));
            }
        }
    }

    if let Some(feedback) = market.feedback.as_ref() {
        footer.push(Line::from(""));
        footer.push(Line::from(feedback.clone()).style(warning));
    }

    footer.push(Line::from(""));
    footer.push(Line::from(i18n::tr("panel-mcp-market-hint")).style(dim));
}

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
                lines.push(
                    Line::from(i18n::tr("panel-mcp-market-deprecated")).style(warning),
                );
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
        lines.push(Line::from(i18n::tr_args(
            "panel-mcp-market-installed-as",
            &[("name".into(), local.clone().into())],
        )).style(warning));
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
