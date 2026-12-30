use super::*;
use peri_theme::builtin::dark_theme;

fn draw(state: &mut ScrollArea, total: usize, height: u16) -> Vec<usize> {
    let mut rows = Vec::new();
    let rect = Rect::new(4, 2, 12, height);
    state.render_rows(
        rect,
        &mut Buffer::empty(rect),
        total,
        &dark_theme(),
        |row, _, _| rows.push(row),
    );
    rows
}

fn pointer(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn follow_only_while_at_bottom_and_resume_after_end() {
    let mut area = ScrollArea::default();
    area.options.stick_to_end = true;
    assert_eq!(draw(&mut area, 10, 3), [7, 8, 9]);
    assert!(area.mouse(pointer(MouseEventKind::ScrollUp, 5, 3)));
    assert_eq!(draw(&mut area, 12, 3), [4, 5, 6]);
    assert!(area.key(KeyEvent::from(KeyCode::End)));
    assert_eq!(draw(&mut area, 13, 2), [11, 12]);
    assert!(!area.key(KeyEvent::from(KeyCode::Down)));
    assert_eq!(draw(&mut area, 1, 4), [0]);
}

#[test]
fn prepend_preserves_position_and_reveal_is_lazy() {
    let mut area = ScrollArea::default();
    area.options.anchor = ScrollAnchor::End;
    area.reveal(9);
    assert_eq!(draw(&mut area, 15, 4), [6, 7, 8, 9]);
    assert_eq!(draw(&mut area, 18, 3), [9, 10, 11]);
    assert!(area.key(KeyEvent::from(KeyCode::PageUp)));
    assert_eq!(draw(&mut area, 18, 3), [7, 8, 9]);
    area.reveal(999_999);
    assert_eq!(draw(&mut area, 1_000_000, 3), [999_997, 999_998, 999_999]);
    assert!(draw(&mut area, 0, 0).is_empty());
}

#[test]
fn last_drawn_geometry_owns_hits_and_drag_capture() {
    use MouseButton::Left;
    use MouseEventKind::{Down, Drag, Up};
    let mut area = ScrollArea::default();
    draw(&mut area, 90, 8);
    assert!(area.mouse(pointer(Down(Left), 15, 3)));
    assert!(area.mouse(pointer(Drag(Left), 30, 20)));
    assert_eq!(area.offset(), 82);
    assert_eq!(area.row_at(4, 2), Some(0));
    assert_eq!(area.row_at(15, 2), None);
    assert!(area.mouse(pointer(Up(Left), 30, 0)));
    assert!(!area.mouse(pointer(Drag(Left), 15, 2)));
    draw(&mut area, 90, 8);
    assert_eq!(area.row_at(4, 2), Some(82));
    assert!(area.mouse(pointer(Down(Left), 15, 8)));
    draw(&mut area, 90, 7);
    assert!(!area.mouse(pointer(Drag(Left), 15, 2)));
}

#[test]
fn drag_in_either_direction_copies_graphemes_not_bytes() {
    use MouseButton::Left;
    use MouseEventKind::{Down, Drag, Up};
    let lines = [Line::from("a中"), Line::from("e\u{301}nd")];
    let mut area = ScrollArea::default();
    area.options.selectable = true;
    let rect = Rect::new(3, 1, 10, 4);
    let mut buf = Buffer::empty(rect);
    let theme = dark_theme();
    area.render_lines(rect, &mut buf, &lines, &theme);
    assert!(area.mouse(pointer(Down(Left), 4, 2)));
    assert!(area.mouse(pointer(Drag(Left), 4, 1)));
    assert!(area.mouse(pointer(Up(Left), 0, 0)));
    assert_eq!(area.selected_text(&lines).as_deref(), Some("中\ne\u{301}"));
    area.render_lines(rect, &mut buf, &lines, &theme);
    assert_eq!(buf[(4, 1)].bg, theme.semantic.surface.selection);
    area.render_lines(rect, &mut buf, &lines[..1], &theme);
    assert_eq!(area.selected_text(&lines), None);
}

#[test]
fn host_reveal_keeps_horizontal_scroll_and_saturates_large_offsets() {
    use ratatui::layout::Position;
    let mut state = ratatui_kit::components::scroll_view::ScrollViewState::default();
    state.set_offset(Position::new(7, 2));
    reveal_row(&mut state, 0, 0, 5);
    assert_eq!(state.offset(), Position::new(7, 2));
    reveal_row(&mut state, 8, 10, 5);
    assert_eq!(state.offset(), Position::new(7, 4));
    reveal_row(&mut state, usize::MAX, usize::MAX, 1);
    assert_eq!(state.offset(), Position::new(7, u16::MAX));
}

#[test]
fn reveal_offset_moves_only_when_the_focused_control_leaves_the_view() {
    for (row, offset, expected) in [
        (2, 5, 2),
        (20, 0, 11),
        (20, 15, 15),
        (45, 0, 36),
        (55, 50, 40),
    ] {
        assert_eq!(reveal_offset(offset, row, 50, 10), expected);
    }
}
