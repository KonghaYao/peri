use super::*;
use crate::slider::Slider;
use crate::switch::Switch;

const ITEMS: &[&str] = &["Alpha", "Beta", "Blue", "东京", "東京"];

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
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
fn activation_and_typeahead_distinguish_cursor_from_choice() {
    let mut list = Listbox::default();
    assert!(list.key(ITEMS, key(KeyCode::Char('b'))));
    assert_eq!(list.highlighted(), 1);
    assert_eq!(list.selected(), None);
    assert!(list.key(ITEMS, key(KeyCode::Char('b'))));
    assert_eq!(list.highlighted(), 2);
    assert!(list.key(ITEMS, key(KeyCode::Enter)));
    assert_eq!(list.selected(), Some(2));
    assert!(list.key(ITEMS, key(KeyCode::Char('東'))));
    assert_eq!(list.highlighted(), 4);
    assert_eq!(list.selected(), Some(2));
    let mut auto = Listbox::automatic(0);
    assert!(auto.key(ITEMS, key(KeyCode::Up)));
    assert_eq!(auto.selected(), Some(4));
    auto.viewport(2, Rect::default());
    assert_eq!(auto.selected(), Some(1));
    auto.viewport(0, Rect::default());
    assert_eq!(auto.selected(), None);
}

#[test]
fn wheel_scrolls_without_moving_selection_and_click_uses_last_frame() {
    let area = Rect::new(7, 3, 10, 2);
    let mut list = Listbox::automatic(0);
    let mut buf = Buffer::empty(area);
    let theme = peri_theme::builtin::dark_theme();
    list.render(ITEMS, area, &mut buf, &theme, true);
    assert!(list.mouse(
        ITEMS,
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            ..click(7, 3)
        }
    ));
    list.render(ITEMS, area, &mut buf, &theme, true);
    assert_eq!(list.selected(), Some(0));
    assert_eq!(buf[(7, 3)].symbol(), "B");
    assert!(!list.mouse(ITEMS, click(6, 3)));
    assert!(list.mouse(ITEMS, click(7, 4)));
    assert_eq!(list.selected(), Some(2));
    list.viewport(1, area);
    assert!(!list.mouse(ITEMS, click(7, 4)));
}

#[test]
fn radio_follows_arrows_and_checkboxes_toggle_independently() {
    let mut radio = Listbox::new(ChoiceKind::RadioGroup, [1]);
    assert!(radio.key(ITEMS, key(KeyCode::Right)));
    assert_eq!(radio.selected(), Some(2));
    let mut checks = Listbox::new(ChoiceKind::CheckboxGroup, [1]);
    checks.viewport(ITEMS.len(), Rect::new(0, 0, 15, 5));
    assert!(checks.mouse(ITEMS, click(1, 3)));
    assert_eq!(checks.selections().collect::<Vec<_>>(), vec![1, 3]);
    assert!(checks.key(ITEMS, key(KeyCode::Char(' '))));
    assert_eq!(checks.selections().collect::<Vec<_>>(), vec![1]);
    checks.disabled = true;
    assert!(!checks.key(ITEMS, key(KeyCode::Home)));
    assert!(!checks.mouse(ITEMS, click(1, 0)));
}

#[test]
fn shift_shrinks_the_range_and_preserves_previous_selections() {
    let mut list = Listbox::new(ChoiceKind::Multiple, [0]);
    list.viewport(5, Rect::new(0, 0, 15, 5));
    list.highlight(2);
    assert!(list.navigate(5, KeyEvent::new(KeyCode::End, KeyModifiers::SHIFT)));
    assert_eq!(list.selections().collect::<Vec<_>>(), vec![0, 2, 3, 4]);
    assert!(list.pointer(
        5,
        MouseEvent {
            modifiers: KeyModifiers::SHIFT,
            ..click(1, 3)
        }
    ));
    assert_eq!(list.selections().collect::<Vec<_>>(), vec![0, 2, 3]);
    assert!(list.pointer(5, click(1, 2)));
    assert_eq!(list.selections().collect::<Vec<_>>(), vec![0, 3]);
}

#[test]
fn popup_escape_and_outside_click_cancel_but_item_click_commits() {
    let area = Rect::new(1, 1, 12, 6);
    let theme = peri_theme::builtin::light_theme();
    let mut buf = Buffer::empty(area);
    let mut select = Select::new(Some(0));
    select.render(ITEMS, area, &mut buf, &theme, true);
    assert!(select.mouse(ITEMS, click(3, 1)));
    assert!(select.key(ITEMS, key(KeyCode::Down)));
    assert!(select.key(ITEMS, key(KeyCode::Esc)));
    assert!(!select.is_open());
    assert_eq!(select.selected(), Some(0));
    select.open();
    select.render(ITEMS, area, &mut buf, &theme, true);
    assert!(select.mouse(ITEMS, click(0, 0)));
    assert!(!select.is_open());
    assert_eq!(select.selected(), Some(0));
    select.open();
    select.render(ITEMS, area, &mut buf, &theme, true);
    assert!(select.mouse(ITEMS, click(1, 4)));
    assert!(!select.is_open());
    assert_eq!(select.selected(), Some(2));
    select.set_disabled(true);
    assert!(!select.mouse(ITEMS, click(3, 1)));
}

#[test]
fn slider_snaps_captures_and_releases_outside() {
    let area = Rect::new(4, 1, 11, 1);
    let mut slider = Slider::new(-0.5, 0.5, 0.25, 0.0);
    slider.render(
        area,
        &mut Buffer::empty(area),
        &peri_theme::builtin::dark_theme(),
        true,
    );
    assert!(slider.mouse(click(6, 1)));
    assert_eq!(slider.value(), -0.25);
    let drag = MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        ..click(40, 9)
    };
    assert!(slider.mouse(drag));
    assert_eq!(slider.value(), 0.5);
    assert!(slider.mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        ..drag
    }));
    assert!(!slider.mouse(drag));
    assert!(slider.key(key(KeyCode::Home)));
    assert_eq!(slider.value(), -0.5);
    slider.set_disabled(true);
    assert!(!slider.key(key(KeyCode::PageUp)));
    assert!(!slider.mouse(click(8, 1)));
}

#[test]
fn switch_is_clickable_only_on_the_rendered_row() {
    let mut switch = Switch::new(false);
    let area = Rect::new(2, 3, 8, 2);
    switch.render(
        "回退",
        area,
        &mut Buffer::empty(area),
        &peri_theme::builtin::light_theme(),
        true,
    );
    assert!(!switch.mouse(click(2, 4)));
    assert!(switch.mouse(click(3, 3)));
    assert!(switch.checked);
    assert!(switch.key(key(KeyCode::Enter)));
    assert!(!switch.checked);
    switch.disabled = true;
    assert!(!switch.toggle());
}

#[test]
fn shift_end_then_space_keeps_far_rows_and_clips_on_shrink() {
    let mut list = Listbox::new(ChoiceKind::Multiple, []);
    let count = 1_000_000_000;
    assert!(list.navigate(count, KeyEvent::new(KeyCode::End, KeyModifiers::SHIFT)));
    assert!(list.navigate(count, key(KeyCode::Char(' '))));
    assert!(list.is_selected(count - 2));
    assert!(!list.is_selected(count - 1));
    list.viewport(4, Rect::default());
    assert_eq!(list.selections().collect::<Vec<_>>(), [0, 1, 2, 3]);
}

#[test]
fn grouped_choices_share_their_prefix_with_wrapped_rows() {
    for kind in [ChoiceKind::RadioGroup, ChoiceKind::CheckboxGroup] {
        let mut group = Listbox::new(kind, [0]);
        let area = Rect::new(0, 0, 12, 2);
        let mut buf = Buffer::empty(area);
        group.render(
            &["A", "B"],
            area,
            &mut buf,
            &peri_theme::builtin::dark_theme(),
            false,
        );
        for y in 0..2 {
            let prefix = kind.prefix(y == 0);
            assert_eq!(prefix.width(), 2);
            assert_eq!(buf[(0, y)].symbol(), prefix.trim_end());
        }
    }
}

#[test]
fn segmented_switch_keeps_one_active_localized_value_and_honors_disabled_state() {
    use ratatui::style::Modifier;
    let theme = peri_theme::builtin::light_theme();
    let mut switch = Switch::new(false);
    for active in [2, 0] {
        let labels = switch.segments("开", "关", &theme);
        assert_eq!(labels[0].content.trim(), "开");
        assert_eq!(labels[2].content.trim(), "关");
        for (index, span) in labels.iter().enumerate() {
            assert_eq!(
                span.style.add_modifier.contains(Modifier::REVERSED),
                index == active
            );
        }
        assert!(switch.toggle());
    }
    switch.disabled = true;
    let labels = switch.segments("on", "off", &theme);
    assert!(labels[2].style.add_modifier.contains(Modifier::DIM));
    assert!(!switch.key(key(KeyCode::Enter)));
}
