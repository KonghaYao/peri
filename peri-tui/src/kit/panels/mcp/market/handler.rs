//! Market 页签键盘 / 鼠标处理。

use peri_middlewares::mcp::registry::ensure_source_transport_policy;
use ratatui_kit::components::scroll_view::ScrollViewState;
use ratatui_kit::crossterm::event::{Event, KeyCode, KeyEventKind};
use ratatui_kit::prelude::{EventResult, State};
use ratatui_kit::ratatui::layout::Rect;

use super::fetch::{dispatch_browse, dispatch_detail, dispatch_install, dispatch_next_page};
use super::render::{FOOTER_ROWS, FOOTER_ROWS_WITH_FEEDBACK, HEADER_ROWS, shows_table};
use super::state::{AddSourceDraft, AddSourceField, MarketDetailAction, MarketState};
use crate::i18n;
use crate::kit::panels::mcp::actions::current_scope;
use peri_tui_components::table::Grid;
use unicode_width::UnicodeWidthStr;

/// The panel has top and bottom borders only. The tabs and source/title
/// occupy the first two header rows; scrolling the table never moves them.
fn focus_input(market: &mut MarketState, area: Rect, row: u16, col: u16) -> bool {
    use super::render::{ALIAS_LABEL, SEARCH_LABEL, URL_LABEL};
    if market.detail.is_some()
        || !area.contains((col, row).into())
        || row.saturating_add(1) >= area.bottom()
    {
        return false;
    }
    let (label, field) = match (row - area.y, market.add_source.is_some()) {
        (3, false) => (SEARCH_LABEL, None),
        (3, true) => (ALIAS_LABEL, Some(AddSourceField::Alias)),
        (4, true) => (URL_LABEL, Some(AddSourceField::Url)),
        _ => return false,
    };
    let label_width = u16::try_from(i18n::tr(label).width()).unwrap_or(u16::MAX);
    let width = area.width.saturating_sub(label_width);
    if width == 0 {
        return false;
    }
    let editor = if let (Some(draft), Some(field)) = (&mut market.add_source, field) {
        draft.field = field;
        draft.active_mut()
    } else {
        market.search_focused = true;
        &mut market.editor
    };
    editor.caret_from_column((col - area.x).saturating_sub(label_width), width, false);
    true
}

pub(crate) fn handle_market_event(
    event: Event,
    area: Option<Rect>,
    sv: State<ScrollViewState>,
    market: State<MarketState>,
) -> EventResult {
    if crate::kit::focus_router::popup_owns_foreground() {
        return EventResult::Ignored;
    }
    market.write().reset_session(current_scope());
    market.write().ensure_sources();

    if let Event::Mouse(mouse) = &event
        && let Some(area) = area
        && let Some((row, col)) = peri_tui_components::panel_mouse::left_down(mouse)
        && focus_input(&mut market.write(), area, row, col)
    {
        return EventResult::Consumed;
    }

    // 草稿独占键盘：别名/URL 输入不能被列表快捷键或页签切换截走。
    if market.read().add_source.is_some() {
        return handle_add_source_event(event, market);
    }

    if let Event::Mouse(mouse) = &event {
        let Some((row, _)) = peri_tui_components::panel_mouse::left_down(mouse) else {
            return EventResult::Ignored;
        };
        let Some(area) = area else {
            return EventResult::Consumed;
        };
        if !shows_table(&market.read()) {
            return EventResult::Consumed;
        }
        // 列表项点击：header/footer 固定，只有条目在 body 内滚动。命中行 = 屏幕
        // 内容行 − header + ScrollView 偏移；偏移与渲染同源，滚动后不会错位。
        if !peri_tui_components::panel_mouse::is_scrollbar_column(mouse, area) {
            let (scroll_start, item_count, feedback) = {
                let guard = market.read();
                (
                    sv.read().offset().y as usize,
                    guard.items.len(),
                    guard.feedback.is_some(),
                )
            };
            let body = table_body(area, feedback);
            if let Some(idx) = Grid::item_at(row, body, scroll_start, item_count) {
                let item = market.read().items.get(idx).cloned();
                if let Some(item) = item {
                    market.write().selected = idx;
                    *sv.write() = ScrollViewState::default();
                    dispatch_detail(market, item.name, item.version);
                }
            }
        }
        return EventResult::Consumed;
    }

    let Event::Key(key) = event else {
        return EventResult::Ignored;
    };
    if key.kind != KeyEventKind::Press {
        return EventResult::Ignored;
    }

    // 详情模式
    if market.read().detail.is_some() {
        match key.code {
            KeyCode::Esc => {
                market.write().close_detail();
                // 详情用自己的滚动位置；回到列表后按列表选中行重新对齐。
                sync_viewport(sv, area, market);
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down => {
                let mut guard = market.write();
                if let Some(detail) = guard.detail.as_mut() {
                    let count = MarketDetailAction::ALL.len();
                    detail.action = if matches!(key.code, KeyCode::Right | KeyCode::Down) {
                        (detail.action + 1) % count
                    } else {
                        (detail.action + count - 1) % count
                    };
                }
            }
            KeyCode::Enter => {
                let action = market
                    .read()
                    .detail
                    .as_ref()
                    .map(|detail| MarketDetailAction::ALL[detail.action]);
                match action {
                    Some(MarketDetailAction::Install) => dispatch_install(market),
                    Some(MarketDetailAction::Back) | None => {
                        market.write().close_detail();
                        sync_viewport(sv, area, market);
                    }
                }
            }
            _ => {}
        }
        return EventResult::Consumed;
    }

    // 搜索框输入
    if market.read().search_focused {
        match key.code {
            KeyCode::Esc => {
                market.write().search_focused = false;
            }
            KeyCode::Enter => {
                market.write().search_focused = false;
                // 新结果替换列表，滚动回顶部（同一次搜索也可能换了内容）。
                *sv.write() = ScrollViewState::default();
                dispatch_browse(market);
            }
            _ => {
                let mut guard = market.write();
                let previous = guard.editor.value().to_owned();
                if guard.editor.key(key) && guard.editor.value() != previous {
                    guard.fetched_once = false;
                }
            }
        }
        return EventResult::Consumed;
    }

    match key.code {
        KeyCode::Char('a') | KeyCode::Char('A') => {
            market.write().begin_add_source();
        }
        KeyCode::Esc => {
            crate::kit::panel_registry::close_active_panel();
        }
        KeyCode::Char('/') => {
            market.write().search_focused = true;
        }
        KeyCode::Char('s') | KeyCode::Char('S') => {
            let mut guard = market.write();
            let next = (guard.source_index + 1) % guard.sources.len().max(1);
            guard.select_source(next);
            drop(guard);
            *sv.write() = ScrollViewState::default();
            dispatch_browse(market);
        }
        KeyCode::Char('r') | KeyCode::Char('R') | KeyCode::Enter
            if market.read().items.is_empty() =>
        {
            *sv.write() = ScrollViewState::default();
            dispatch_browse(market);
        }
        KeyCode::Enter => {
            let item = market
                .read()
                .items
                .get(market.read().selected)
                .map(|item| (item.name.clone(), item.version.clone()));
            if let Some((name, version)) = item {
                // 详情从顶部开始，不继承列表的滚动偏移。
                *sv.write() = ScrollViewState::default();
                dispatch_detail(market, name, version);
            }
        }
        KeyCode::Up => {
            {
                let mut guard = market.write();
                if guard.selected > 0 {
                    guard.selected -= 1;
                }
            }
            sync_viewport(sv, area, market);
        }
        KeyCode::Down => {
            {
                let mut guard = market.write();
                if guard.selected + 1 < guard.items.len() {
                    guard.selected += 1;
                } else if guard.next_cursor.is_some() {
                    drop(guard);
                    dispatch_next_page(market);
                }
            }
            sync_viewport(sv, area, market);
        }
        KeyCode::Char('n') | KeyCode::Char('N') => {
            if market.read().next_cursor.is_some() {
                dispatch_next_page(market);
            }
        }
        KeyCode::Char('r') | KeyCode::Char('R') => {
            *sv.write() = ScrollViewState::default();
            dispatch_browse(market);
        }
        _ => {}
    }
    EventResult::Consumed
}

/// 底部固定行数：提示恒在，有反馈时多两行。
fn footer_rows(with_feedback: bool) -> usize {
    if with_feedback {
        FOOTER_ROWS_WITH_FEEDBACK
    } else {
        FOOTER_ROWS
    }
}

fn table_body(area: Rect, feedback: bool) -> Rect {
    Grid::body(
        area,
        HEADER_ROWS,
        footer_rows(feedback) + super::super::mcp_panel::projection_error_rows(),
    )
}

fn sync_viewport(sv: State<ScrollViewState>, area: Option<Rect>, market: State<MarketState>) {
    let Some(area) = area else {
        return;
    };
    let state = market.read();
    if shows_table(&state) {
        let body = table_body(area, state.feedback.is_some());
        Grid::reveal(&mut sv.write(), state.selected, state.items.len(), body);
    }
}

/// 草稿键盘：Tab/Enter 在别名 ↔ URL 间前进；URL 上 Enter 保存，Esc 取消。
fn handle_add_source_event(event: Event, market: State<MarketState>) -> EventResult {
    let Event::Key(key) = event else {
        return EventResult::Consumed;
    };
    if key.kind != KeyEventKind::Press {
        return EventResult::Ignored;
    }
    match key.code {
        KeyCode::Esc => market.write().cancel_add_source(),
        KeyCode::Tab | KeyCode::BackTab => {
            if let Some(draft) = market.write().add_source.as_mut() {
                draft.toggle_field();
            }
        }
        KeyCode::Enter => {
            let at_url = market
                .read()
                .add_source
                .as_ref()
                .is_some_and(|draft| draft.field == AddSourceField::Url);
            if at_url {
                submit_add_source(market);
            } else if let Some(draft) = market.write().add_source.as_mut() {
                draft.field = AddSourceField::Url;
            }
        }
        _ => {
            if let Some(draft) = market.write().add_source.as_mut() {
                draft.active_mut().key(key);
            }
        }
    }
    EventResult::Consumed
}

/// 校验通过后落盘、加入来源表、选中并浏览；失败留在草稿并给出可见反馈。
fn submit_add_source(market: State<MarketState>) {
    let validated = {
        let guard = market.read();
        let Some(draft) = guard.add_source.as_ref() else {
            return;
        };
        validate_add_source_draft(draft, &guard.sources)
    };
    let (alias, url) = match validated {
        Ok(pair) => pair,
        Err(message) => {
            market.write().feedback = Some(message);
            return;
        }
    };

    if let Err(message) = persist_registry_source(&alias, &url) {
        market.write().feedback = Some(message);
        return;
    }

    let index = {
        let mut guard = market.write();
        guard.sources.push((alias.clone(), url, false));
        guard.add_source = None;
        guard.sources.len() - 1
    };
    market.write().select_source(index);
    dispatch_browse(market);
    // begin_fetch 会清空 feedback，成功提示放到浏览启动之后。
    market.write().feedback = Some(i18n::tr_args(
        "panel-mcp-market-add-source-added",
        &[("alias".into(), alias.into())],
    ));
}

/// 别名去首尾空白后非空且不含空白；URL 走来源传输策略（公网必须 HTTPS）。
fn validate_add_source_draft(
    draft: &AddSourceDraft,
    sources: &[(String, String, bool)],
) -> Result<(String, String), String> {
    let alias = draft.alias.value().trim().to_string();
    if alias.is_empty() {
        return Err(i18n::tr("panel-mcp-market-add-source-empty-alias"));
    }
    if alias.chars().any(char::is_whitespace) {
        return Err(i18n::tr("panel-mcp-market-add-source-invalid-alias"));
    }
    let url = draft.url.value().trim().to_string();
    ensure_source_transport_policy(&url).map_err(|error| {
        i18n::tr_args(
            "panel-mcp-market-add-source-invalid-url",
            &[("detail".into(), error.to_string().into())],
        )
    })?;
    if sources.iter().any(|(existing, _, _)| existing == &alias) {
        return Err(i18n::tr_args(
            "panel-mcp-market-add-source-exists",
            &[("alias".into(), alias.clone().into())],
        ));
    }
    Ok((alias, url))
}

/// 沿用 TUI 配置写入边界：句柄缺失或落盘失败都返回可见错误，不发布半成品。
fn persist_registry_source(alias: &str, url: &str) -> Result<(), String> {
    let handle = crate::kit::atoms::PERI_CONFIG_HANDLE
        .get()
        .ok_or_else(|| i18n::tr("panel-mcp-market-config-unavailable"))?;
    let mut next = handle.read().clone();
    next.config.mcp_registries.insert(
        alias.to_owned(),
        peri_config::McpRegistrySourceConfig {
            url: url.to_owned(),
            disabled: false,
        },
    );
    if !crate::kit::config_service::persist_candidate_with(&next, crate::config::save_effective) {
        return Err(i18n::tr("panel-mcp-market-add-source-save-failed"));
    }
    *handle.write() = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_matches_tab_header_and_excludes_feedback() {
        let area = Rect::new(2, 5, 60, 14);
        let body = Grid::body(area, HEADER_ROWS, FOOTER_ROWS);
        assert_eq!(body.height, 6);
        let first = area.y + 1 + HEADER_ROWS as u16 + 3;
        assert_eq!(Grid::item_at(first, body, 0, 10), Some(0));
        assert_eq!(Grid::item_at(first, body, 4, 10), Some(4));
        let smaller = Grid::body(area, HEADER_ROWS, footer_rows(true));
        assert_eq!(smaller.height + 2, body.height);
        assert_eq!(Grid::item_at(smaller.bottom(), smaller, 4, 10), None);
    }
}
