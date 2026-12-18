use super::*;
use ratatui::crossterm::event::KeyModifiers;

fn fixture(key: &str) -> ReviewState {
    let variant = VARIANTS.iter().find(|v| v.key == key).unwrap();
    let StoryState::Review(state) = (variant.initial)() else {
        panic!("expected a review fixture");
    };
    state
}

fn frame(state: &mut ReviewState, area: Rect) -> Buffer {
    let mut buf = Buffer::empty(area);
    render(state, area, &mut buf);
    buf
}

fn row(buf: &Buffer, y: u16) -> String {
    (buf.area.x..buf.area.right())
        .map(|x| buf[(x, y)].symbol())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[test]
fn edit_preserves_signs_and_totals_when_the_gutter_is_hidden() {
    let mut state = fixture("edit");
    let wide = frame(&mut state, Rect::new(0, 0, 80, 12));
    assert_eq!(row(&wide, 0), "▾ src/title.rs +3 −2");
    assert!(row(&wide, 3).contains("25 - "));
    assert!(row(&wide, 5).contains("25 + "));
    assert_eq!(wide[(7, 3)].fg, theme().semantic.diff.remove);
    assert_eq!(wide[(7, 5)].fg, theme().semantic.diff.add);
    assert_eq!(wide[(79, 3)].bg, theme().semantic.diff.remove_bg);
    assert_eq!(wide[(79, 5)].bg, theme().semantic.diff.add_bg);
    assert!(row(&wide, 6).contains('新'));
    let narrow = frame(&mut state, Rect::new(0, 0, 15, 12));
    assert!(row(&narrow, 0).ends_with("… +3 −2"));
    assert!(row(&narrow, 3).starts_with("│ - "));
    assert!(row(&narrow, 5).starts_with("│ + "));
    assert!(row(&narrow, 6).ends_with('…'));
}

#[test]
fn truncation_counts_include_both_new_file_budget_and_later_hunks() {
    for (key, counts, last, more) in [
        ("new-file", "+9", 8, "… +3 more lines"),
        ("multi-hunk", "+3 −3", 8, "… +4 more lines"),
    ] {
        let buf = frame(&mut fixture(key), Rect::new(0, 0, 80, 12));
        assert!(row(&buf, 0).ends_with(counts));
        assert_eq!(row(&buf, last).trim(), more);
        assert!(row(&buf, last + 1).is_empty());
    }
}

#[test]
fn short_preview_keeps_fold_target_pinned_and_clamps_after_resize() {
    let area = Rect::new(8, 6, 32, 4);
    let mut state = fixture("new-file");
    let before = frame(&mut state, area);
    let mut wheel = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: area.x - 1,
        row: area.y,
        modifiers: KeyModifiers::NONE,
    };
    assert!(!mouse(&mut state, &wheel, area));
    wheel.column = area.x;
    assert!(mouse(&mut state, &wheel, area));
    assert_eq!(state.scroll, WHEEL_ROWS);
    assert!(mouse(&mut state, &wheel, area));
    let end = frame(&mut state, area);
    assert_eq!(row(&before, area.y), row(&end, area.y));
    assert!(row(&end, area.bottom() - 1).contains("+3 more lines"));
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        ..wheel
    };
    assert!(mouse(&mut state, &click, area));
    assert!(!mouse(&mut state, &wheel, area));
    let folded = frame(&mut state, area);
    assert!(row(&folded, area.y).starts_with('▸'));
    assert!(row(&folded, area.y + 1).is_empty());
    assert!(mouse(&mut state, &click, area));
    let taller = frame(&mut state, Rect { height: 20, ..area });
    assert!(row(&taller, area.y + 1).contains("@@"));
    assert_eq!(state.scroll, 0);
}
