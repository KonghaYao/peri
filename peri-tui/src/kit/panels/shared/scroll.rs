//! 选中行与滚动视口对齐：键盘导航后保证当前行仍在可视范围内。

use ratatui_kit::components::scroll_view::ScrollViewState;
use ratatui_kit::ratatui::layout::Position;

pub(crate) fn keep_selection_visible(
    state: &mut ScrollViewState,
    selected: usize,
    count: usize,
    viewport: usize,
) {
    if count == 0 || viewport == 0 {
        return;
    }
    let max_start = count.saturating_sub(viewport);
    let mut start = state.offset().y as usize;
    if selected < start {
        start = selected;
    } else if selected >= start.saturating_add(viewport) {
        start = selected.saturating_add(1).saturating_sub(viewport);
    }
    state.set_offset(Position::new(0, start.min(max_start) as u16));
}
