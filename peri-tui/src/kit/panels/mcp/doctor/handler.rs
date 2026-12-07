//! Doctor 页签键盘 / 鼠标处理。

use ratatui_kit::components::scroll_view::ScrollViewState;
use ratatui_kit::crossterm::event::{Event, KeyCode, KeyEventKind};
use ratatui_kit::prelude::{EventResult, State};
use ratatui_kit::ratatui::layout::Rect;

use super::render::TREE_START_ROW;
use super::run::{dispatch_deep, dispatch_recheck};
use super::state::DoctorState;
use crate::kit::atoms::McpViewTab;
use crate::kit::panels::mcp::McpView;
use crate::kit::panels::shared::scroll::keep_selection_visible;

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
            let scroll_start = sv.read().offset().y as usize;
            let item_count = doctor.read().visible.len();
            if let Some(idx) = doctor_row_at(mouse, area, scroll_start, item_count) {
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

/// 鼠标内容行 → 诊断树行号。
///
/// 页签/汇总/空行不参与命中；`scroll_start` 是 ScrollView 的行偏移，
/// 与渲染同源，滚动后点击不会错位到别的实例。
fn doctor_row_at(
    mouse: &ratatui_kit::crossterm::event::MouseEvent,
    area: Rect,
    scroll_start: usize,
    item_count: usize,
) -> Option<usize> {
    let row = mouse.row.saturating_sub(area.y).saturating_sub(1) as usize;
    if row >= area.height.saturating_sub(2) as usize {
        return None;
    }
    let idx = (scroll_start + row).checked_sub(TREE_START_ROW)?;
    (idx < item_count).then_some(idx)
}

/// 键盘移动后把选中行带回视口。内容高度按实际渲染行数计算，
/// 尾部反馈行不占树行号。
fn sync_viewport(sv: State<ScrollViewState>, area: Option<Rect>, doctor: State<DoctorState>) {
    let Some(area) = area else {
        return;
    };
    let state = doctor.read();
    if state.visible.is_empty() {
        return;
    }
    let tree_rows = state.visible.len();
    let footer_rows = if state.feedback.is_some() { 4 } else { 2 };
    let total = TREE_START_ROW + tree_rows + footer_rows;
    let viewport = area.height.saturating_sub(2) as usize;
    keep_selection_visible(
        &mut sv.write(),
        TREE_START_ROW + state.selected,
        total,
        viewport,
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
        height: 10,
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
        // 屏幕行 = 边框 1 行 + 内容视觉行；树从内容第 3 行开始。
        assert_eq!(doctor_row_at(&mouse(AREA.y + 1 + 3), AREA, 0, 10), Some(0));
        assert_eq!(doctor_row_at(&mouse(AREA.y + 1 + 3), AREA, 4, 10), Some(4));
    }

    #[test]
    fn mouse_hit_ignores_header_footer_and_border() {
        for visual in 0..TREE_START_ROW {
            assert_eq!(
                doctor_row_at(&mouse(AREA.y + 1 + visual as u16), AREA, 0, 10),
                None
            );
        }
        // 树只有 3 行时，footer 行按内容行号落空；底部边框同样不可点。
        assert_eq!(doctor_row_at(&mouse(AREA.y + 1 + 6), AREA, 0, 3), None);
        assert_eq!(
            doctor_row_at(&mouse(AREA.y + 1 + AREA.height - 2), AREA, 0, 10),
            None
        );
    }
}
