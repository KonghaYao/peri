//! Doctor 页签键盘 / 鼠标处理。

use peri_tui_components::panel_mouse::ListLayout;
use ratatui_kit::crossterm::event::{Event, KeyCode, KeyEventKind};
use ratatui_kit::prelude::{EventResult, State};
use ratatui_kit::ratatui::layout::Rect;

use super::run::{dispatch_deep, dispatch_recheck};
use super::state::DoctorState;
use crate::kit::atoms::McpViewTab;
use crate::kit::panels::mcp::McpView;

pub(crate) fn handle_doctor_event(
    event: Event,
    area: Option<Rect>,
    doctor: State<DoctorState>,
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
        if !peri_tui_components::panel_mouse::is_scrollbar_column(mouse, area)
            && let Some(idx) = peri_tui_components::panel_mouse::hit_item(
                mouse,
                area,
                ListLayout {
                    header_rows: 3,
                    item_rows: 1,
                    footer_rows: 2,
                    visible_items: 20,
                    scroll_start: 0,
                    item_count: doctor.read().visible.len(),
                },
            )
        {
            doctor.write().selected = idx;
            doctor.write().toggle_expand();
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
            let mut guard = doctor.write();
            if guard.selected > 0 {
                guard.selected -= 1;
            }
        }
        KeyCode::Down => {
            let mut guard = doctor.write();
            if guard.selected + 1 < guard.visible.len() {
                guard.selected += 1;
            }
        }
        KeyCode::Enter | KeyCode::Right => {
            doctor.write().toggle_expand();
        }
        KeyCode::Char('f') | KeyCode::Char('F') => {
            doctor.write().toggle_filter();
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
                if let Some(index) = index {
                    *selected.write() = index;
                }
            }
        }
        _ => {}
    }
    EventResult::Consumed
}
