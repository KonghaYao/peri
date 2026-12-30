use super::*;

fn app(path: &'static str) -> Box<Preview> {
    let StoryState::Explorer(state) = preview(path) else {
        unreachable!()
    };
    state
}

fn draw(state: &mut Preview, width: u16) {
    let area = Rect::new(4, 3, width, 18);
    state.render(area, &mut Buffer::empty(area));
}

fn click(column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn click_folder_then_file_switches_preview_and_focus() {
    let mut state = app("src");
    draw(&mut state, 90);
    assert!(state.mouse(click(7, 5)));
    draw(&mut state, 90);
    assert_eq!(state.path(), "src/markdown");
    assert!(!state.tree.current().unwrap().expanded);
    assert!(state.key(KeyCode::Right.into()));
    draw(&mut state, 90);
    assert!(state.mouse(click(11, 6)));
    draw(&mut state, 90);
    assert_eq!(state.path(), "src/markdown/boundary.rs");
    assert!(state.reading);
    assert!(state.key(KeyCode::PageDown.into()));
    assert!(state.reader.offset() > 0);
    assert!(state.key(KeyCode::Tab.into()));
    assert!(!state.reading);
    assert!(!state.key(KeyCode::Esc.into()));
    draw(&mut state, 32);
    assert!(state.tree_area.bottom() <= state.read_area.y);
}

#[test]
fn appending_by_mouse_and_key_preserves_manual_reading_position() {
    let mut state = app(LOG);
    draw(&mut state, 80);
    let start = state.reader.offset();
    assert!(state.mouse(click(state.append.x, state.append.y)));
    draw(&mut state, 80);
    assert_eq!(state.reader.offset(), start + 1);
    assert!(state.key(KeyCode::Home.into()));
    assert!(state.key(KeyCode::Char('+').into()));
    draw(&mut state, 80);
    assert_eq!(state.reader.offset(), 0);
}
