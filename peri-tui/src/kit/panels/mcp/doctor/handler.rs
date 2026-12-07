//! Doctor 页签键盘 / 鼠标处理。

use ratatui_kit::components::scroll_view::ScrollViewState;
use ratatui_kit::crossterm::event::{Event, KeyCode, KeyEventKind};
use ratatui_kit::prelude::{EventResult, State};
use ratatui_kit::ratatui::layout::Rect;

use super::render::{
    FOOTER_ROWS, FOOTER_ROWS_WITH_FEEDBACK, HEADER_ROWS, TABLE_ROWS_AFTER_DATA,
    TABLE_ROWS_BEFORE_DATA,
};
use super::run::{dispatch_deep, dispatch_recheck};
use super::state::DoctorState;
use crate::kit::atoms::McpViewTab;
use crate::kit::panels::mcp::McpView;
use crate::kit::panels::shared::scroll::keep_row_visible;

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_doctor_event(
    event: Event,
    area: Option<Rect>,
    doctor: State<DoctorState>,
    sv: State<ScrollViewState>,
    active_tab: State<McpViewTab>,
    view: State<McpView>,
    detail_key: State<Option<String>>,
    selected: State<usize>,
) -> EventResult {
    if crate::kit::focus_router::popup_owns_foreground() {
        return EventResult::Ignored;
    }

    if let Event::Mouse(mouse) = &event {
        let Some(area) = area else {
            return EventResult::Consumed;
        };
        if peri_tui_components::panel_mouse::left_down(mouse).is_none() {
            return EventResult::Ignored;
        }
        if !peri_tui_components::panel_mouse::is_scrollbar_column(mouse, area) {
            // 先把偏移与行数取成局部值：read guard 若活到 if-let 块内，下面的
            // doctor.write()/sv.write() 会自锁——点击诊断项会直接卡死。
            let (scroll_start, item_count, footer_rows) = {
                let state = doctor.read();
                (
                    sv.read().offset().y as usize,
                    state.visible.len(),
                    footer_rows(state.feedback.is_some()),
                )
            };
            let viewport = body_viewport(area, footer_rows);
            if let Some(idx) = doctor_row_at(mouse, area, scroll_start, viewport, item_count) {
                doctor.write().selected = idx;
                doctor.write().toggle_expand();
                sync_viewport(sv, Some(area), doctor);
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

    match key.code {
        KeyCode::Esc => {
            crate::kit::panel_registry::close_active_panel();
        }
        KeyCode::Up => {
            {
                let mut guard = doctor.write();
                if guard.selected > 0 {
                    guard.selected -= 1;
                }
            }
            sync_viewport(sv, area, doctor);
        }
        KeyCode::Down => {
            {
                let mut guard = doctor.write();
                if guard.selected + 1 < guard.visible.len() {
                    guard.selected += 1;
                }
            }
            sync_viewport(sv, area, doctor);
        }
        KeyCode::Enter | KeyCode::Right => {
            doctor.write().toggle_expand();
            sync_viewport(sv, area, doctor);
        }
        KeyCode::Char('f') | KeyCode::Char('F') => {
            doctor.write().toggle_filter();
            sync_viewport(sv, area, doctor);
        }
        KeyCode::Char('r') | KeyCode::Char('R') => {
            dispatch_recheck(doctor);
        }
        KeyCode::Char('d') | KeyCode::Char('D') => {
            dispatch_deep(doctor);
        }
        KeyCode::Char('g') | KeyCode::Char('G') => {
            if let Some(instance) = doctor.read().selected_instance() {
                // 跳回 Installed 详情。
                let index = crate::kit::atoms::MCP_SERVERS
                    .state()
                    .read()
                    .iter()
                    .position(|server| server.name == instance);
                *active_tab.write() = McpViewTab::Installed;
                *detail_key.write() = Some(instance);
                *view.write() = McpView::Detail;
                *sv.write() = ScrollViewState::default();
                if let Some(index) = index {
                    *selected.write() = index;
                }
            }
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

/// 鼠标屏幕行 → 诊断树行号。
///
/// header/footer 固定在 ScrollView 之外，不参与命中；`scroll_start` 是 body
/// 内的行偏移，与 ScrollView 同源，滚动后点击不会错位到别的实例。
/// Table 自己的上边框、表头、表头分隔线也要跳过，数据行从
/// `TABLE_ROWS_BEFORE_DATA` 之后开始。
fn doctor_row_at(
    mouse: &ratatui_kit::crossterm::event::MouseEvent,
    area: Rect,
    scroll_start: usize,
    viewport: usize,
    item_count: usize,
) -> Option<usize> {
    let content_row = mouse.row.saturating_sub(area.y).saturating_sub(1) as usize;
    let in_body = content_row.checked_sub(HEADER_ROWS)?;
    if in_body >= viewport {
        return None;
    }
    let idx = scroll_start
        .checked_add(in_body)?
        .checked_sub(TABLE_ROWS_BEFORE_DATA)?;
    (idx < item_count).then_some(idx)
}

/// 键盘移动后把选中行带回视口。只有树本身在 ScrollView 内滚动，
/// 视口高度按固定 header/footer 扣除；表格上下的固定行也要计入内容总高。
fn sync_viewport(sv: State<ScrollViewState>, area: Option<Rect>, doctor: State<DoctorState>) {
    let Some(area) = area else {
        return;
    };
    let state = doctor.read();
    if state.visible.is_empty() {
        return;
    }
    let viewport = body_viewport(area, footer_rows(state.feedback.is_some()));
    keep_row_visible(
        &mut sv.write(),
        state.selected,
        state.visible.len(),
        viewport,
        TABLE_ROWS_BEFORE_DATA,
        TABLE_ROWS_AFTER_DATA,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui_kit::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    const AREA: Rect = Rect {
        x: 2,
        y: 5,
        width: 60,
        height: 11,
    };

    fn mouse(row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 4,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn mouse_hit_maps_scroll_offset_to_tree_row() {
        // 第一个数据行在固定 header 与表格上边框/表头/分隔线之后。
        let viewport = body_viewport(AREA, FOOTER_ROWS);
        assert_eq!(viewport, 4);
        let first_data_row = AREA.y + 1 + HEADER_ROWS as u16 + TABLE_ROWS_BEFORE_DATA as u16;
        assert_eq!(
            doctor_row_at(&mouse(first_data_row), AREA, 0, viewport, 10),
            Some(0)
        );
        assert_eq!(
            doctor_row_at(&mouse(first_data_row), AREA, 4, viewport, 10),
            Some(4)
        );
    }

    #[test]
    fn mouse_hit_ignores_header_footer_and_border() {
        let viewport = body_viewport(AREA, FOOTER_ROWS);
        for visual in 0..HEADER_ROWS {
            assert_eq!(
                doctor_row_at(&mouse(AREA.y + 1 + visual as u16), AREA, 0, viewport, 10),
                None
            );
        }
        // 表格自己的上边框/表头/分隔线不可点。
        for visual in 0..TABLE_ROWS_BEFORE_DATA {
            assert_eq!(
                doctor_row_at(
                    &mouse(AREA.y + 1 + HEADER_ROWS as u16 + visual as u16),
                    AREA,
                    0,
                    viewport,
                    10
                ),
                None
            );
        }
        // footer 固定在 body 视口之外，即使树还有更多行也不可点。
        let footer_row = AREA.y + 1 + HEADER_ROWS as u16 + viewport as u16;
        assert_eq!(
            doctor_row_at(&mouse(footer_row), AREA, 0, viewport, 10),
            None
        );
        // 底部边框同样不可点。
        assert_eq!(
            doctor_row_at(&mouse(AREA.y + AREA.height - 1), AREA, 0, viewport, 10),
            None
        );
    }
}
