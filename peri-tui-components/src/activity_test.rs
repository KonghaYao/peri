use super::*;
use crate::style::strip_line_colors;
use peri_theme::builtin::{dark_theme, light_theme};

#[test]
fn background_rows_fit_even_when_only_the_marker_fits() {
    let row = || ActivityRow {
        symbol: "●",
        status: ActivityStatus::Running,
        label: "构建",
        description: "long 👩‍💻 job",
        elapsed: Some("1m40s".into()),
    };
    for theme in [dark_theme(), light_theme()] {
        let sem = &theme.semantic;
        for width in 0..=36 {
            let line = row().line(width, sem);
            assert!(line.width() <= width, "width {width}: {line}");
            if width > 0 {
                assert!(line.to_string().starts_with('●'));
            }
            if width >= 13 {
                assert_eq!(line.width(), width);
                assert!(line.to_string().ends_with("1m40s"));
            }
        }
        let line = row().line(36, sem);
        assert_eq!(line.spans[0].style.fg, Some(sem.status.running));
        assert_eq!(line.spans[2].style.fg, Some(sem.text.muted));
        assert_eq!(line.spans[4].style.fg, Some(sem.text.primary));
        assert_eq!(line.spans.last().unwrap().style.fg, Some(sem.text.muted));
    }
}

#[test]
fn failure_remains_visible_and_bold_on_nested_rows_without_color() {
    let mut sem = light_theme().semantic;
    sem.status.error = Color::Indexed(137);
    sem.text.muted = Color::Indexed(88);
    for level in [ActivityLevel::Primary, ActivityLevel::Nested] {
        let mut spans = Vec::new();
        ActivitySummary {
            level,
            label: "Read",
            summary: "字e\u{301}👩‍💻 long filename",
            suffix: "",
        }
        .append_to(&mut spans, 18, Some("Failed"), &sem);
        let line = Line::from(spans);
        assert!(line.width() <= 18);
        assert_eq!(line.spans[0].style.fg, Some(sem.text.muted));
        assert_eq!(
            line.spans[0].style.add_modifier.contains(Modifier::BOLD),
            level == ActivityLevel::Primary,
        );
        assert_eq!(line.spans.last().unwrap().style.fg, Some(sem.status.error));
        let plain = strip_line_colors(&line);
        assert!(plain.to_string().ends_with(" — Failed"));
        assert!(
            plain
                .spans
                .last()
                .unwrap()
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
    }
}

#[test]
fn heading_animation_keeps_count_static_and_inside_budget() {
    let sem = dark_theme().semantic;
    for phase in [None, Some(0), Some(900)] {
        let line = Line::from(group_heading(
            "Read · Shell",
            " · 1 failed",
            16,
            phase,
            &sem,
        ));
        assert_eq!(line.width(), 16);
        assert!(line.to_string().ends_with(" · 1 failed"));
        let suffix = line.spans.last().unwrap();
        assert_eq!(suffix.style, Style::new().fg(sem.status.error));
    }
}

#[test]
fn indexed_palette_uses_its_secondary_body_color() {
    let mut text = dark_theme().semantic.text;
    text.primary = Color::Indexed(240);
    text.secondary = Color::Indexed(118);
    assert_eq!(process_body_color(&text), text.secondary);
}
