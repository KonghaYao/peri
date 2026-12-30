use super::*;
use peri_theme::builtin::dark_theme;

fn rows() -> Vec<[Span<'static>; 2]> {
    ["alpha", "beta", "东区你好", "delta"]
        .map(|label| [Span::raw(label), Span::raw("9")])
        .into()
}

fn click(x: u16, y: u16) -> MouseEvent {
    MouseEvent {
        column: x,
        row: y,
        kind: MouseEventKind::Down(MouseButton::Left),
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn even_columns_clip_and_leave_rounding_remainder_to_the_last() {
    let columns = [
        TableColumn::new("a", None),
        TableColumn::new("b", Some(2)),
        TableColumn::new("c", None),
    ];
    let widths = |width| {
        column_rects(&columns, Rect::new(0, 0, width, 2))
            .iter()
            .map(|r| r.width)
            .collect::<Vec<_>>()
    };
    assert_eq!(widths(11), [3, 2, 4]);
    assert_eq!(widths(2), [0, 1, 0]);
    assert_eq!(widths(0), [0, 0, 0]);
}

#[test]
fn wheel_keeps_cursor_and_hits_last_painted_body() {
    let mut table = Table::default();
    let columns = [
        TableColumn::new("Name", None),
        TableColumn::new("Age", Some(3)).right(),
    ];
    let area = Rect::new(2, 2, 9, 3);
    let rows = rows();
    let mut buf = Buffer::empty(area);
    let draw = |table: &mut Table, buf: &mut Buffer| {
        table.render(&columns, &rows, area, buf, &dark_theme(), true)
    };
    draw(&mut table, &mut buf);
    assert_eq!(table.mouse(rows.len(), click(3, 2)), TableEvent::Ignored);
    assert_eq!(table.mouse(rows.len(), click(1, 3)), TableEvent::Ignored);
    let wheel = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        ..click(3, 3)
    };
    assert_eq!(table.mouse(rows.len(), wheel), TableEvent::Handled);
    assert_eq!(table.highlighted(), 0);
    buf.reset();
    draw(&mut table, &mut buf);
    assert_eq!(buf[(2, 4)].symbol(), "东");
    assert_eq!(buf[(6, 4)].symbol(), "…");
    assert_eq!(buf[(10, 4)].symbol(), "9");
    assert_eq!(
        table.mouse(rows.len(), click(2, 4)),
        TableEvent::Activated(2)
    );
    assert_eq!(table.highlighted(), 2);
}

#[test]
fn typeahead_selection_and_empty_transition() {
    let mut table = Table::multiple();
    let rows = rows();
    assert_eq!(
        table.key(&rows, KeyCode::Char('b').into()),
        TableEvent::Handled
    );
    assert_eq!(table.highlighted(), 1);
    assert_eq!(
        table.key(&rows, KeyCode::Enter.into()),
        TableEvent::SelectionChanged
    );
    assert_eq!(
        table.key(&rows, KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT)),
        TableEvent::SelectionChanged
    );
    assert_eq!(table.selections().collect::<Vec<_>>(), [1, 2]);
    let area = Rect::new(5, 3, 12, 2);
    table.render(
        &[],
        &rows[..0],
        area,
        &mut Buffer::empty(area),
        &dark_theme(),
        true,
    );
    assert_eq!(table.selections().next(), None);
    assert_eq!(
        table.key(&rows[..0], KeyCode::Enter.into()),
        TableEvent::Ignored
    );
}

#[test]
fn disabled_table_keeps_selection_and_ignores_clicks_and_typeahead() {
    let mut table = Table::default().with_loop(false);
    let rows = rows();
    let area = Rect::new(1, 1, 18, 6);
    let columns = [TableColumn::new("Name", None)];
    let theme = dark_theme();
    let mut buf = Buffer::empty(area);
    table.render(&columns, &rows, area, &mut buf, &theme, true);
    assert_eq!(table.key(&rows, KeyCode::Up.into()), TableEvent::Handled);
    assert_eq!(
        table.key(&rows, KeyCode::Enter.into()),
        TableEvent::Activated(0)
    );
    table.set_disabled(true);
    table.render(&columns, &rows, area, &mut buf, &theme, true);
    assert_eq!(buf[(1, 2)].fg, theme.semantic.text.dim);
    assert_eq!(table.mouse(rows.len(), click(1, 3)), TableEvent::Ignored);
    assert_eq!(
        table.key(&rows, KeyCode::Char('b').into()),
        TableEvent::Ignored
    );
    assert_eq!(table.selections().collect::<Vec<_>>(), [0]);
}

#[test]
fn scrolling_grid_ignores_fixed_rows_borders_overflow_and_empty_views() {
    let panel = Rect::new(2, 5, 60, 14);
    let body = Grid::body(panel, 4, 2);
    assert_eq!((body.y, body.height), (10, 6));
    for screen_row in 0..body.y + 3 {
        assert_eq!(Grid::item_at(screen_row, body, 0, 2), None);
    }
    assert_eq!(Grid::item_at(13, body, 0, 2), Some(0));
    assert_eq!(Grid::item_at(14, body, 0, 2), Some(1));
    assert_eq!(Grid::item_at(15, body, 0, 2), None); // bottom border
    assert_eq!(Grid::item_at(16, body, 0, 10), None); // fixed footer
    assert_eq!(Grid::item_at(10, body, 4, 10), Some(1));
    assert_eq!(Grid::item_at(10, body, 100, 10), None);
    assert_eq!(Grid::item_at(11, body, usize::MAX, 10), None);
    assert_eq!(Grid::item_at(10, body, 4, 0), None);
    assert!(Grid::body(panel, usize::MAX, usize::MAX).is_empty());
}

#[test]
fn scrolling_grid_reveals_data_rows_without_scrolling_past_the_border() {
    use ratatui_kit::components::scroll_view::ScrollViewState;
    let mut state = ScrollViewState::default();
    let body = Rect::new(0, 5, 30, 5);
    for (row, start) in [(4, 3), (19, 18), (0, 3)] {
        Grid::reveal(&mut state, row, 20, body);
        assert_eq!(state.offset().y, start);
        assert!(
            body.rows()
                .any(|r| Grid::item_at(r.y, body, start.into(), 20) == Some(row))
        );
    }
    Grid::reveal(&mut state, 0, 1, body);
    assert_eq!(state.offset().y, 0);
}
