//! Market 页签键盘 / 鼠标处理。

use peri_tui_components::panel_mouse::ListLayout;
use ratatui_kit::crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui_kit::prelude::{EventResult, State};
use ratatui_kit::ratatui::layout::Rect;

use super::fetch::{dispatch_browse, dispatch_detail, dispatch_install, dispatch_next_page};
use super::state::{MarketDetailAction, MarketState};
use crate::kit::panels::mcp::actions::current_scope;

pub(crate) fn handle_market_event(
    event: Event,
    area: Option<Rect>,
    market: State<MarketState>,
) -> EventResult {
    if crate::kit::focus_router::popup_owns_foreground() {
        return EventResult::Ignored;
    }
    market.write().reset_session(current_scope());
    market.write().ensure_sources();

    if let Event::Mouse(mouse) = &event {
        let Some((row, col)) = peri_tui_components::panel_mouse::left_down(mouse) else {
            return EventResult::Ignored;
        };
        let Some(area) = area else {
            return EventResult::Consumed;
        };
        if market.read().detail.is_some() {
            // 详情动作：内容行大约在 tab(1)+空行后；用相对行简化命中。
            let content_row = row.saturating_sub(area.y).saturating_sub(1);
            let mut guard = market.write();
            if let Some(detail) = guard.detail.as_mut() {
                // 动作行在详情尾部：粗略按最后两个可点行处理不够稳，改为按选中切换后 Enter。
                let _ = (content_row, col);
                let _ = detail;
            }
            return EventResult::Consumed;
        }
        // 列表项点击（来源 1 + 搜索 1 + 空行 1 = header 3；每项 2 行）
        if !peri_tui_components::panel_mouse::is_scrollbar_column(mouse, area)
            && let Some(idx) = peri_tui_components::panel_mouse::hit_item(
                mouse,
                area,
                ListLayout {
                    header_rows: 4, // tab bar 在外壳；本内容区从 source 起算，外层已含 tab
                    item_rows: 2,
                    footer_rows: 2,
                    visible_items: 12,
                    scroll_start: 0,
                    item_count: market.read().items.len(),
                },
            )
        {
            let mut guard = market.write();
            if let Some(item) = guard.items.get(idx).cloned() {
                guard.selected = idx;
                drop(guard);
                dispatch_detail(market, item.name, item.version);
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
                dispatch_browse(market);
            }
            KeyCode::Backspace => {
                let mut guard = market.write();
                guard.editor.text.pop();
                guard.fetched_once = false;
            }
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                let mut guard = market.write();
                guard.editor.text.push(ch);
                guard.fetched_once = false;
            }
            _ => {}
        }
        return EventResult::Consumed;
    }

    match key.code {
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
            dispatch_browse(market);
        }
        KeyCode::Char('r') | KeyCode::Char('R') | KeyCode::Enter
            if market.read().items.is_empty() =>
        {
            dispatch_browse(market);
        }
        KeyCode::Enter => {
            let item = market
                .read()
                .items
                .get(market.read().selected)
                .map(|item| (item.name.clone(), item.version.clone()));
            if let Some((name, version)) = item {
                dispatch_detail(market, name, version);
            }
        }
        KeyCode::Up => {
            let mut guard = market.write();
            if guard.selected > 0 {
                guard.selected -= 1;
            }
        }
        KeyCode::Down => {
            let mut guard = market.write();
            if guard.selected + 1 < guard.items.len() {
                guard.selected += 1;
            } else if guard.next_cursor.is_some() {
                drop(guard);
                dispatch_next_page(market);
            }
        }
        KeyCode::Char('n') | KeyCode::Char('N') => {
            if market.read().next_cursor.is_some() {
                dispatch_next_page(market);
            }
        }
        KeyCode::Char('r') | KeyCode::Char('R') => {
            dispatch_browse(market);
        }
        _ => {}
    }
    EventResult::Consumed
}
