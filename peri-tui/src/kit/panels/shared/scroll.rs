//! 选中行与滚动视口对齐：键盘导航后保证当前行仍在可视范围内。

use ratatui_kit::components::scroll_view::ScrollViewState;
use ratatui_kit::ratatui::layout::Position;

pub(crate) fn keep_selection_visible(
    state: &mut ScrollViewState,
    selected: usize,
    count: usize,
    viewport: usize,
) {
    keep_row_visible(state, selected, count, viewport, 0, 0);
}

/// 内容里带固定前后缀时（如表格上边框/表头/下边框）的选中行对齐。
///
/// `preamble`/`suffix` 是数据行之外的固定行数，`selected` 仍是数据行下标。
pub(crate) fn keep_row_visible(
    state: &mut ScrollViewState,
    selected: usize,
    count: usize,
    viewport: usize,
    preamble: usize,
    suffix: usize,
) {
    if count == 0 || viewport == 0 {
        return;
    }
    let total = count.saturating_add(preamble).saturating_add(suffix);
    let max_start = total.saturating_sub(viewport);
    let mut start = state.offset().y as usize;
    let row = selected.saturating_add(preamble);
    if row < start {
        start = row;
    } else if row >= start.saturating_add(viewport) {
        start = row.saturating_add(1).saturating_sub(viewport);
    }
    state.set_offset(Position::new(0, start.min(max_start) as u16));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_stays_inside_scrollable_prefix_content() {
        let mut state = ScrollViewState::default();
        // 20 个数据行，前 3 行是表头/边框，后 1 行是下边框。
        keep_row_visible(&mut state, 4, 20, 5, 3, 1);
        // 第 4 行在内容第 7 行，视口 5 行时起点 3：可见内容 3..8。
        assert_eq!(state.offset().y, 3);
        keep_row_visible(&mut state, 19, 20, 5, 3, 1);
        // 末尾不能滚过 (20 + 4) - 5 = 19，且选中行仍在视口内。
        assert_eq!(state.offset().y, 18);
        keep_row_visible(&mut state, 0, 20, 5, 3, 1);
        assert_eq!(state.offset().y, 3);
        keep_row_visible(&mut state, 0, 20, 5, 0, 0);
        assert_eq!(state.offset().y, 0);
    }
}
