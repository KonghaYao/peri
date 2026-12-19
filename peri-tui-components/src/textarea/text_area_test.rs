use super::*;

#[test]
fn explicit_base_style_controls_cursor_line_and_padding() {
    let mut state = TextAreaState::default();
    state.insert_str("ab");
    let area = Rect::new(0, 0, 8, 2);
    let mut buffer = Buffer::empty(area);
    let base = Style::default().fg(Color::Green).bg(Color::Reset);
    let cursor = Style::default().bg(Color::Blue);
    TextArea::new(cursor, Style::default())
        .base_style(base)
        .render_ref(area, &mut buffer, &mut state);

    assert_eq!(buffer[(0, 0)].fg, Color::Green);
    assert_eq!(buffer[(0, 0)].bg, Color::Reset);
    assert_eq!(buffer[(2, 0)].bg, Color::Blue);
    assert_eq!(buffer[(5, 0)].fg, Color::Green);
    assert_eq!(buffer[(5, 0)].bg, Color::Reset);
}

#[test]
fn width_reserve_changes_wrapping_without_moving_origin() {
    let mut state = TextAreaState::default();
    state.insert_str("abcde");
    let area = Rect::new(2, 1, 5, 3);
    let mut original = Buffer::empty(Rect::new(0, 0, 8, 5));
    let mut full_width = original.clone();
    TextArea::new(Style::default(), Style::default())
        .show_cursor(false)
        .render_ref(area, &mut original, &mut state);
    TextArea::new(Style::default(), Style::default())
        .width_reserve(0)
        .show_cursor(false)
        .render_ref(area, &mut full_width, &mut state);

    assert_eq!(original[(2, 1)].symbol(), "a");
    assert_eq!(original[(2, 2)].symbol(), "d");
    assert_eq!(full_width[(2, 1)].symbol(), "a");
    assert_eq!(full_width[(6, 1)].symbol(), "e");
    assert_eq!(full_width[(2, 2)].symbol(), " ");
}

#[test]
fn zero_width_reserve_keeps_trailing_cursor_visible_on_a_full_row() {
    for height in [1, 2] {
        let mut state = TextAreaState::default();
        state.insert_str("abcde");
        let area = Rect::new(0, 0, 5, height);
        let mut buffer = Buffer::empty(area);
        TextArea::new(Style::default().bg(Color::Blue), Style::default())
            .width_reserve(0)
            .render_ref(area, &mut buffer, &mut state);

        let cursor_row = height - 1;
        assert_eq!(buffer[(0, cursor_row)].symbol(), "e");
        assert_eq!(buffer[(1, cursor_row)].symbol(), " ");
        assert_eq!(buffer[(1, cursor_row)].bg, Color::Blue);
        if height == 2 {
            assert_eq!(buffer[(3, 0)].symbol(), "d");
            assert_eq!(buffer[(4, 0)].symbol(), " ");
        }
    }
}

#[test]
fn width_reserve_larger_than_area_keeps_a_one_cell_viewport() {
    let mut state = TextAreaState::default();
    state.insert_str("abc");
    let area = Rect::new(0, 0, 2, 4);
    let mut buffer = Buffer::empty(area);
    TextArea::new(Style::default(), Style::default())
        .width_reserve(u16::MAX)
        .show_cursor(false)
        .render_ref(area, &mut buffer, &mut state);
    assert_eq!(buffer[(0, 0)].symbol(), "a");
    assert_eq!(buffer[(0, 1)].symbol(), "b");
    assert_eq!(buffer[(0, 2)].symbol(), "c");
}

#[test]
fn theme_keeps_cursor_and_selection_distinct_without_colors() {
    use ratatui::style::Modifier;
    let area = Rect::new(0, 0, 8, 1);
    for mut theme in [
        peri_theme::builtin::dark_theme(),
        peri_theme::builtin::light_theme(),
    ] {
        theme.component.input.cursor_bg = Color::Indexed(31);
        theme.component.input.cursor_fg = Color::Indexed(15);
        let styles = TextAreaStyles::from_theme(&theme);
        assert_eq!(
            styles.placeholder.fg,
            Some(theme.component.input.placeholder)
        );
        let mut editor = TextAreaState::default();
        editor.insert_str("中a");
        editor.selection_start = Some(0);
        let mut buf = Buffer::empty(area);
        TextArea::with_styles(styles).render_ref(area, &mut buf, &mut editor);
        assert_eq!(buf[(0, 0)].bg, theme.semantic.surface.selection);
        // The REVERSED cell displays the token pair in the opposite order.
        assert_eq!(buf[(3, 0)].fg, theme.component.input.cursor_bg);
        assert_eq!(buf[(3, 0)].bg, theme.component.input.cursor_fg);
        crate::style::strip_buffer_colors(&mut buf);
        assert!(buf[(0, 0)].modifier.contains(Modifier::UNDERLINED));
        assert!(buf[(3, 0)].modifier.contains(Modifier::REVERSED));
        assert!(!buf[(4, 0)].modifier.contains(Modifier::REVERSED));
    }
}
