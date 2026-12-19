use super::*;
use crate::style::strip_line_colors;
use peri_theme::builtin::{dark_theme, light_theme};
use ratatui::style::Color;

#[test]
fn focus_and_shortcuts_have_independent_roles_from_status_colors() {
    let mut theme = dark_theme();
    theme.component.panel.row_selected = Color::Indexed(12);
    theme.component.panel.title = Color::Indexed(13);
    theme.semantic.accent = Color::Indexed(14);
    let styles = FormStyles::from_theme(&theme);
    let [marker, label] = styles.field_prefix("模型".into(), true);
    assert_eq!(marker.width(), styles.marker(false).width());
    assert_eq!(marker.content, "❯ ");
    assert_eq!(label.style.fg, Some(theme.component.panel.row_selected));
    assert_eq!(label.style.bg, None);
    assert!(label.style.add_modifier.contains(Modifier::BOLD));
    assert_eq!(styles.title.fg, Some(theme.component.panel.title));
    let hints = styles.hints([("Enter", "确认".into()), ("Esc", "返回".into())]);
    assert_eq!(hints.to_string(), "Enter 确认  Esc 返回");
    assert_eq!(hints.spans[0].style.fg, Some(theme.semantic.accent));
    assert_eq!(hints.spans[1].style.fg, Some(theme.semantic.text.muted));
}

#[test]
fn buttons_and_carets_match_their_components_and_survive_no_color() {
    for theme in [dark_theme(), light_theme()] {
        let styles = FormStyles::from_theme(&theme);
        let action = styles.action("OK", ButtonTone::Primary, true);
        assert_eq!(
            action.spans[1].style,
            button_style(
                ButtonChrome::Filled,
                ButtonTone::Primary,
                ButtonState::Focused,
                &theme
            )
        );
        let value = Line::from(styles.editable_value("完成", 2, 5));
        let caret = value.spans.last().unwrap();
        assert_eq!(caret.content, " ");
        assert_eq!(caret.style, TextAreaStyles::from_theme(&theme).cursor);
        let plain = strip_line_colors(&value);
        assert_eq!(value.width(), plain.width());
        let plain_caret = &plain.spans.last().unwrap().style;
        assert!(plain_caret.add_modifier.contains(Modifier::REVERSED));
        assert_eq!((plain_caret.fg, plain_caret.bg), (None, None));
    }
}

#[test]
fn focused_value_keeps_a_whole_grapheme_or_a_single_cursor_cell() {
    let styles = FormStyles::from_theme(&dark_theme());
    for (value, cursor, expected) in [
        ("abc界def", 3, "界"),
        ("abc👩‍💻def", 4, "👩‍💻"),
        ("abce\u{301}def", 4, "e\u{301}"),
        ("abc", usize::MAX, " "),
        ("", 0, " "),
    ] {
        assert!(styles.editable_value(value, cursor, 0).is_empty());
        for budget in 1..=12 {
            let line = Line::from(styles.editable_value(value, cursor, budget));
            assert!(line.width() <= budget, "{value:?}, budget={budget}");
            let mut cursors = line.spans.iter().filter(|s| s.style == styles.cursor);
            assert_eq!(
                cursors.next().unwrap().content,
                if expected.width() <= budget {
                    expected
                } else {
                    " "
                }
            );
            assert!(cursors.next().is_none());
        }
    }
}

#[test]
fn long_values_are_grouped_into_context_spans() {
    let styles = FormStyles::from_theme(&light_theme());
    let value = format!("{}X{}", "a".repeat(1_000), "界".repeat(1_000));
    let line = Line::from(styles.editable_value(&value, 1_000, 80));
    assert!(line.spans.len() <= 5);
    assert!(line.to_string().starts_with('‹'));
    assert!(line.to_string().ends_with('›'));
    assert_eq!(
        line.spans
            .iter()
            .find(|s| s.style == styles.cursor)
            .unwrap()
            .content,
        "X"
    );
}
