//! Market 页签键盘 / 鼠标处理。

use peri_middlewares::mcp::registry::ensure_source_transport_policy;
use ratatui_kit::components::scroll_view::ScrollViewState;
use ratatui_kit::crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui_kit::prelude::{EventResult, State};
use ratatui_kit::ratatui::layout::Rect;

use super::fetch::{dispatch_browse, dispatch_detail, dispatch_install, dispatch_next_page};
use super::render::{
    FOOTER_ROWS, FOOTER_ROWS_WITH_FEEDBACK, HEADER_ROWS, TABLE_ROWS_AFTER_DATA,
    TABLE_ROWS_BEFORE_DATA,
};
use super::state::{AddSourceDraft, AddSourceField, MarketDetailAction, MarketState};
use crate::i18n;
use crate::kit::panels::mcp::actions::current_scope;
use crate::kit::panels::shared::scroll::keep_row_visible;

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

    // 草稿独占键盘：别名/URL 输入不能被列表快捷键或页签切换截走。
    if market.read().add_source.is_some() {
        return handle_add_source_event(event, market);
    }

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

/// body 视口行数：内容区扣除上下边框、固定 header 与 footer。
fn body_viewport(area: Rect, footer_rows: usize) -> usize {
    usize::from(area.height)
        .saturating_sub(2)
        .saturating_sub(HEADER_ROWS)
        .saturating_sub(footer_rows)
}

/// 键盘移动后把选中条目带回视口；偏移按表格前缀行数换算，与渲染同源。
fn sync_viewport(sv: State<ScrollViewState>, area: Option<Rect>, market: State<MarketState>) {
    let Some(area) = area else {
        return;
    };
    let state = market.read();
    if state.detail.is_some() || state.items.is_empty() {
        return;
    }
    let viewport = body_viewport(area, footer_rows(state.feedback.is_some()));
    keep_row_visible(
        &mut sv.write(),
        state.selected,
        state.items.len(),
        viewport,
        TABLE_ROWS_BEFORE_DATA,
        TABLE_ROWS_AFTER_DATA,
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
    let row_in_body = scroll_start.checked_add(in_body)?;
    let item = row_in_body.checked_sub(TABLE_ROWS_BEFORE_DATA)?;
    (item < item_count).then_some(item)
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
        KeyCode::Backspace => {
            if let Some(draft) = market.write().add_source.as_mut() {
                draft.active_mut().pop();
            }
        }
        KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            if let Some(draft) = market.write().add_source.as_mut() {
                draft.active_mut().push(ch);
            }
        }
        _ => {}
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
    let alias = draft.alias.trim().to_string();
    if alias.is_empty() {
        return Err(i18n::tr("panel-mcp-market-add-source-empty-alias"));
    }
    if alias.chars().any(char::is_whitespace) {
        return Err(i18n::tr("panel-mcp-market-add-source-invalid-alias"));
    }
    let url = draft.url.trim().to_string();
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

    const AREA: Rect = Rect {
        x: 0,
        y: 5,
        width: 60,
        height: 14,
    };

    /// 未滚动时第一条数据在屏幕上的行：上边框 + 表头 + 表头分隔线之后。
    fn first_data_row() -> u16 {
        AREA.y + 1 + HEADER_ROWS as u16 + TABLE_ROWS_BEFORE_DATA as u16
    }

    #[test]
    fn mouse_hit_maps_scroll_offset_to_item() {
        let viewport = body_viewport(AREA, FOOTER_ROWS);
        assert_eq!(viewport, 6);
        assert_eq!(
            market_item_at(first_data_row(), AREA, 0, viewport, 10),
            Some(0)
        );
        // 前缀 3 行滚出视口后，视口首行是 item 1；点击即命中它。
        assert_eq!(
            market_item_at(AREA.y + 1 + HEADER_ROWS as u16, AREA, 4, viewport, 10),
            Some(1)
        );
        // 数据行单行高：body 行偏移 +1 就是下一个条目。
        assert_eq!(
            market_item_at(first_data_row(), AREA, 1, viewport, 10),
            Some(1)
        );
    }

    #[test]
    fn mouse_hit_ignores_header_footer_and_overflow() {
        let viewport = body_viewport(AREA, FOOTER_ROWS);
        // 固定 header（页签/来源/搜索/翻页提示）不命中。
        for visual in 0..HEADER_ROWS {
            assert_eq!(
                market_item_at(AREA.y + 1 + visual as u16, AREA, 0, viewport, 10),
                None
            );
        }
        // 表格上边框、表头、表头分隔线不命中。
        for prefix in 0..TABLE_ROWS_BEFORE_DATA {
            let row = first_data_row() - TABLE_ROWS_BEFORE_DATA as u16 + prefix as u16;
            assert_eq!(market_item_at(row, AREA, 0, viewport, 2), None);
        }
        // footer 固定在 body 视口之外，即使列表还有更多项也不可点。
        let footer_row = AREA.y + 1 + HEADER_ROWS as u16 + viewport as u16;
        assert_eq!(market_item_at(footer_row, AREA, 0, viewport, 10), None);
        // 最后一项之后的下边框不属于任何条目。
        let bottom_border = first_data_row() + 2;
        assert_eq!(market_item_at(bottom_border, AREA, 0, viewport, 2), None);
        // 滚动偏移越过最后一项也不命中。
        assert_eq!(
            market_item_at(AREA.y + 1 + HEADER_ROWS as u16, AREA, 100, viewport, 2),
            None
        );
    }
}
