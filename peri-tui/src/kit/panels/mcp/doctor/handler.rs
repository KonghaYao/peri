//! Doctor 页签键盘 / 鼠标处理。

use ratatui_kit::components::scroll_view::ScrollViewState;
use ratatui_kit::crossterm::event::{Event, KeyCode, KeyEventKind};
use ratatui_kit::prelude::{EventResult, State};
use ratatui_kit::ratatui::layout::Rect;

use super::render::{FOOTER_ROWS, FOOTER_ROWS_WITH_FEEDBACK, HEADER_ROWS, shows_table};
use super::run::{dispatch_deep, dispatch_recheck};
use super::state::DoctorState;
use crate::kit::atoms::McpViewTab;
use crate::kit::panels::mcp::McpView;
use peri_tui_components::table::Grid;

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
            let (scroll_start, item_count, feedback) = {
                let state = doctor.read();
                if !shows_table(&state) {
                    return EventResult::Consumed;
                }
                (
                    sv.read().offset().y as usize,
                    state.visible.len(),
                    state.feedback.is_some(),
                )
            };
            let body = table_body(area, feedback);
            if let Some(idx) = Grid::item_at(mouse.row, body, scroll_start, item_count) {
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

fn table_body(area: Rect, feedback: bool) -> Rect {
    Grid::body(
        area,
        HEADER_ROWS,
        footer_rows(feedback) + super::super::mcp_panel::projection_error_rows(),
    )
}

fn sync_viewport(sv: State<ScrollViewState>, area: Option<Rect>, doctor: State<DoctorState>) {
    let Some(area) = area else {
        return;
    };
    let state = doctor.read();
    if shows_table(&state) {
        let body = table_body(area, state.feedback.is_some());
        Grid::reveal(&mut sv.write(), state.selected, state.visible.len(), body);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_matches_tab_header_and_excludes_feedback() {
        let area = Rect::new(2, 5, 60, 11);
        let body = Grid::body(area, HEADER_ROWS, FOOTER_ROWS);
        assert_eq!(body.height, 4);
        let first = area.y + 1 + HEADER_ROWS as u16 + 3;
        assert_eq!(Grid::item_at(first, body, 0, 10), Some(0));
        assert_eq!(Grid::item_at(first, body, 4, 10), Some(4));
        let smaller = Grid::body(area, HEADER_ROWS, footer_rows(true));
        assert_eq!(smaller.height + 2, body.height);
        assert_eq!(Grid::item_at(smaller.bottom(), smaller, 4, 10), None);
    }
}
