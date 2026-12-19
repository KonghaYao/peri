use crate::genui::{library, render};
use crate::markdown::GenUiSegment;

fn lines(source: &str, width: usize) -> Vec<String> {
    let segment = GenUiSegment::parse(source.to_owned(), false, library::library().unwrap());
    assert!(segment.errors.is_empty(), "{:?}", segment.errors);
    let output = render(&segment, width, &peri_theme::builtin::dark_theme(), None);
    assert!(output.lines.iter().all(|line| line.width() <= width));
    output.lines.iter().map(ToString::to_string).collect()
}

const SOURCE: &str = r#"root = Stack([
    Table(["方案", "p95 ms", "状态"], [["direct", 72, "正常"], ["background", 108, "观察"]], "延迟"),
    Button("复查", @ToAssistant("复查延迟"))
])"#;

#[test]
fn natural_width_keeps_short_numbers_aligned_and_long_names_whole() {
    // 10 + 6 + 4 display columns, plus 10 columns of chrome.
    let rows = lines(SOURCE, 30);
    assert_eq!(rows[0], "延迟");
    assert_eq!(rows[4], "│ direct     │     72 │ 正常 │");
    assert_eq!(rows[6], "│ background │    108 │ 观察 │");
}

#[test]
fn markdown_wraps_the_grid_before_using_the_last_resort_text_fallback() {
    let segment = GenUiSegment::parse(SOURCE.into(), false, library::library().unwrap());
    let theme = peri_theme::builtin::light_theme();
    for width in [80, 29, 12, 2, 80] {
        let output = render(&segment, width, &theme, None);
        assert!(output.lines.iter().all(|line| line.width() <= width));
        let rows = output
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        if width < 29 {
            assert!(
                rows.concat().starts_with(
                    "延迟方案: directp95 ms: 72状态: 正常方案: backgroundp95 ms: 108状态: 观察"
                ),
                "{rows:?}"
            );
        } else {
            assert!(rows[1].starts_with('┌'), "{rows:?}");
            assert!(
                rows.iter()
                    .any(|r| r.contains("background") && r.contains("108")),
                "{rows:?}"
            );
        }
        if width >= 12 {
            let [button] = output.buttons.as_slice() else {
                panic!("missing button")
            };
            assert_eq!(rows[button.line_start], " 复查 ");
        }
    }
}

#[test]
fn complex_graphemes_and_multiline_cells_do_not_pass_through_char_grid() {
    let source = r#"root = Stack([Table(["name", "detail"], [["é👩‍💻", "first\nsecond"]])])"#;
    for width in [3, 9, 80] {
        assert_eq!(
            lines(source, width).concat(),
            "name: é👩‍💻detail: firstsecond"
        );
    }
}

#[test]
fn empty_records_do_not_create_fake_values() {
    let source = r#"root = Stack([Table(["language", "version"], [], "Tools")])"#;
    assert_eq!(lines(source, 8).concat(), "Toolslanguage · version");
}

#[test]
fn cramped_view_does_not_bypass_shape_and_expansion_limits() {
    for (columns, rows, error) in [
        (vec!["x"], vec![vec!["one", "two"]], "column count"),
        (vec!["x"; 33], vec![], "dimensions"),
        (vec!["x"], vec![vec!["a"]; 257], "dimensions"),
        (
            vec!["a".repeat(2048).as_str()],
            vec![vec!["b"]; 256],
            "buffer",
        ),
    ] {
        let source = format!("root = Stack([Table({columns:?}, {rows:?})])");
        let text = lines(&source, 8).concat();
        assert!(text.contains(error), "{text}");
    }
}

#[test]
fn partial_tail_row_preserves_complete_records_without_inventing_cells() {
    let prefix = r#"root = Stack([Table(["plan", "latency"], [["direct", 72], ["preview""#;
    let segment = GenUiSegment::parse(prefix.to_owned(), true, library::library().unwrap());
    assert!(segment.parsed.incomplete);
    let theme = peri_theme::builtin::dark_theme();
    for width in [16, 80] {
        let output = render(&segment, width, &theme, None);
        let text = output
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<String>();
        assert!(text.contains("direct") && text.contains("72"), "{text}");
        assert!(
            !text.contains("preview") && !text.contains("gen-ui:"),
            "{text}"
        );
        let closed = format!("{prefix}]])])");
        assert!(lines(&closed, width).concat().contains("preview"));
    }
}

#[test]
fn completed_short_rows_stay_visible_before_the_fence_closes() {
    let source = r#"root = Table(["a","b"], [["first",1],["second"]])"#;
    let segment = GenUiSegment::parse(source.into(), true, library::library().unwrap());
    for width in [10, 40, 80] {
        let output = render(&segment, width, &peri_theme::builtin::dark_theme(), None);
        let values = output
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        assert!(values.concat().contains("second"), "{values:?}");
        assert_eq!(values, lines(source, width));
    }
}
