//! Shared scrollbar chrome for the message transcript and nested detail view.

use peri_theme::atoms::THEME_ATOM;
use peri_tui_components::scrollbar::{ScrollbarStyles, VerticalBar};
use ratatui_kit::prelude::ComponentDrawer;
use ratatui_kit::ratatui::layout::Rect;

/// Draw the transcript/detail scrollbar from the raw content offset.
///
/// The bar derives thumb geometry once; the message area's hit testing builds the
/// same [`VerticalBar`] for the same frame.
pub(crate) fn draw_scrollbar(
    drawer: &mut ComponentDrawer,
    area: Rect,
    content_length: usize,
    offset: usize,
    viewport_length: usize,
) {
    if content_length <= viewport_length || area.is_empty() {
        return;
    }
    let Some(bar) = VerticalBar::new(area.height, viewport_length, content_length, offset) else {
        return;
    };
    let theme_state = THEME_ATOM.state();
    let ScrollbarStyles { thumb, arrow } = ScrollbarStyles::from_theme(&theme_state.read());
    bar.paint(area, drawer.buffer_mut(), thumb, arrow);
}

#[test]
fn monochrome_thumbs_match_their_interactive_tracks() {
    use peri_tui_components::scrollbar::{HorizontalBar, horizontal_scrollbar_line};
    use ratatui_kit::ratatui::style::Modifier;
    use ratatui_kit::ratatui::{buffer::Buffer, widgets::Widget};

    let area = Rect::new(0, 0, 12, 12);
    let mut buffer = Buffer::empty(area);
    let ScrollbarStyles { thumb, arrow } =
        ScrollbarStyles::from_theme(&peri_theme::builtin::dark_theme());
    let horizontal = HorizontalBar::new(10, 5, 20, 7).unwrap();
    horizontal_scrollbar_line(10, &horizontal, thumb, arrow)
        .render(Rect::new(0, 0, 10, 1), &mut buffer);
    let vertical = VerticalBar::new(10, 5, 20, 7).unwrap();
    vertical.paint(Rect::new(11, 0, 1, 10), &mut buffer, thumb, arrow);
    peri_tui_components::style::strip_buffer_colors(&mut buffer);
    for cell in 0..horizontal.track {
        let on_thumb =
            (horizontal.thumb_start..horizontal.thumb_start + horizontal.thumb_len).contains(&cell);
        assert_eq!(
            buffer[(1 + cell as u16, 0)]
                .modifier
                .contains(Modifier::REVERSED),
            on_thumb
        );
        assert_eq!(
            buffer[(11, 1 + cell as u16)]
                .modifier
                .contains(Modifier::REVERSED),
            on_thumb
        );
    }
}
