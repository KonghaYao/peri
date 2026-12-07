//! Market 页签键盘 / 鼠标处理。

use ratatui_kit::components::scroll_view::ScrollViewState;
use ratatui_kit::crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui_kit::prelude::{EventResult, State};
use ratatui_kit::ratatui::layout::Rect;

use super::fetch::{dispatch_browse, dispatch_detail, dispatch_install, dispatch_next_page};
use super::render::{FOOTER_ROWS, FOOTER_ROWS_WITH_FEEDBACK, HEADER_ROWS, ITEM_ROWS};
use super::state::{MarketDetailAction, MarketState};
use crate::kit::panels::mcp::actions::current_scope;
use crate::kit::panels::shared::scroll::keep_selection_visible;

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
        // 列表项点击：header/footer 固定，只有条目在 body 内滚动。命中行 = 屏幕
        // 内容行 − header + ScrollView 偏移；偏移与渲染同源，滚动后不会错位。
        if !peri_tui_components::panel_mouse::is_scrollbar_column(mouse, area) {
            let (scroll_start, item_count, footer_rows) = {
                let guard = market.read();
                (
                    sv.read().offset().y as usize,
                    guard.items.len(),
                    footer_rows(guard.feedback.is_some()),
                )
            };
            let viewport = body_viewport(area, footer_rows);
            if let Some(idx) = market_item_at(row, area, scroll_start, viewport, item_count) {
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

/// body 视口行数：内容区扣除上下边框、固定 header 与 footer。
fn body_viewport(area: Rect, footer_rows: usize) -> usize {
    usize::from(area.height)
        .saturating_sub(2)
        .saturating_sub(HEADER_ROWS)
        .saturating_sub(footer_rows)
}

/// 键盘移动后把选中条目带回视口；偏移按条目行高换算，与渲染同源。
fn sync_viewport(sv: State<ScrollViewState>, area: Option<Rect>, market: State<MarketState>) {
    let Some(area) = area else {
        return;
    };
    let state = market.read();
    if state.detail.is_some() || state.items.is_empty() {
        return;
    }
    let viewport = body_viewport(area, footer_rows(state.feedback.is_some()));
    keep_selection_visible(
        &mut sv.write(),
        state.selected * ITEM_ROWS,
        state.items.len() * ITEM_ROWS,
        viewport,
    );
}

/// 鼠标屏幕行 → 列表项索引。
///
/// header/footer 固定在 ScrollView 之外，不参与命中；`scroll_start` 是 body
/// 内的行偏移，与渲染同源，滚动后点击不会错位。
fn market_item_at(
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
    let row_in_body = scroll_start + in_body;
    if row_in_body >= item_count.saturating_mul(ITEM_ROWS) {
        return None;
    }
    Some(row_in_body / ITEM_ROWS)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 0,
        y: 5,
        width: 60,
        height: 14,
    };

    #[test]
    fn mouse_hit_maps_scroll_offset_to_item() {
        let viewport = body_viewport(AREA, FOOTER_ROWS);
        assert_eq!(viewport, 6);
        let first_body_row = AREA.y + 1 + HEADER_ROWS as u16;
        assert_eq!(
            market_item_at(first_body_row, AREA, 0, viewport, 10),
            Some(0)
        );
        assert_eq!(
            market_item_at(first_body_row, AREA, ITEM_ROWS, viewport, 10),
            Some(1)
        );
        // 滚轮可能停在条目中间；仍应命中同一项。
        assert_eq!(
            market_item_at(first_body_row, AREA, ITEM_ROWS + 1, viewport, 10),
            Some(1)
        );
    }

    #[test]
    fn mouse_hit_ignores_header_footer_and_overflow() {
        let viewport = body_viewport(AREA, FOOTER_ROWS);
        for visual in 0..HEADER_ROWS {
            assert_eq!(
                market_item_at(AREA.y + 1 + visual as u16, AREA, 0, viewport, 10),
                None
            );
        }
        // footer 固定在 body 视口之外，即使列表还有更多项也不可点。
        let footer_row = AREA.y + 1 + HEADER_ROWS as u16 + viewport as u16;
        assert_eq!(market_item_at(footer_row, AREA, 0, viewport, 10), None);
        // 最后一项之后的「加载更多」行不属于任何条目。
        assert_eq!(
            market_item_at(
                AREA.y + 1 + HEADER_ROWS as u16,
                AREA,
                2 * ITEM_ROWS,
                viewport,
                2
            ),
            None
        );
    }
}
