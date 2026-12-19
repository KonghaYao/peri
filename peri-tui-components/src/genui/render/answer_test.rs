use crate::genui::{GenUiRender, library, render};
use crate::markdown::GenUiSegment;
use unicode_width::UnicodeWidthStr;

fn draw(source: &str, width: usize, partial: bool) -> GenUiRender {
    let segment = GenUiSegment::parse(source.into(), partial, library::library().unwrap());
    let output = render(&segment, width, &peri_theme::builtin::light_theme(), None);
    assert!(
        output.lines.iter().all(|l| l.width() <= width),
        "{width}: {output:?}"
    );
    output
}

fn text(output: &GenUiRender) -> String {
    output
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

const REPORT: &str = r#"root = Stack([Card([
    Changes([{label: "冷启动", before: "940 ms", after: "620 ms"},
             {label: "p95", before: "15.60 ms", after: "10.31 ms"}], "同机回放"),
    Callout("风险", "未验证 é 👩‍💻", "warning"),
    Button("复查", @ToAssistant("复查"))
])])"#;

#[test]
fn changes_align_on_display_columns_and_keep_units_in_a_narrow_card() {
    for width in [0, 1, 2, 8, 12, 24, 40, 80, 120] {
        let output = draw(REPORT, width, false);
        if width < 8 {
            continue;
        }
        let shown = text(&output);
        assert!(!shown.contains("gen-ui:"), "{shown}");
        assert!(shown.contains('!') || width < 10);
        let compact = shown.replace([' ', '\n', '│'], "");
        assert!(
            compact.contains("冷启动940ms→620msp9515.60ms→10.31ms"),
            "{shown}"
        );
        assert!(compact.contains("风险未验证é👩‍💻"), "{shown}");
        let [button] = output.buttons.as_slice() else {
            panic!("{shown}")
        };
        assert!(output.lines[button.line_start].to_string().contains("复") || width == 8);
        if width >= 40 {
            let arrows = shown
                .lines()
                .filter_map(|line| line.split_once('→').map(|(l, _)| l.width()))
                .collect::<Vec<_>>();
            assert_eq!(arrows.len(), 2);
            assert_eq!(arrows[0], arrows[1], "{shown}");
        }
    }
}

#[test]
fn progress_keeps_the_fraction_even_if_the_bar_does_not_fit() {
    for width in [1, 2, 8, 18, 40, 120] {
        let shown = text(&draw(r#"root = Progress("验收", 999, 1000)"#, width, false));
        assert!(
            shown
                .split_whitespace()
                .collect::<String>()
                .contains("99%999/1000"),
            "{shown}"
        );
        assert_eq!(shown.contains('━'), width >= 40);
        if width >= 40 {
            assert!(shown.ends_with('─'));
        }
    }
    let done = text(&draw(r#"root = Progress("验收", 48, 48)"#, 80, false));
    assert!(
        done.contains("100%  48/48") && !done.contains('─'),
        "{done}"
    );
}

#[test]
fn partial_rows_do_not_invent_a_change_and_closed_invalid_data_is_diagnosed() {
    let prefix =
        r#"root = Changes([{label:"a", before:"1s", after:"2s"}, {label:"b", before:"3s","#;
    let shown = text(&draw(prefix, 40, true));
    assert!(
        shown.contains("1s → 2s") && !shown.contains("3s") && !shown.contains("gen-ui:"),
        "{shown}"
    );
    for source in [
        r#"root = Changes([{label:"a", before:"1", after:""}])"#,
        r#"root = Changes([])"#,
        r#"root = Callout("Missing", "")"#,
        r#"root = Progress("x", 1, 0)"#,
        r#"root = Progress("x", 4, 3)"#,
        r#"root = Progress("x", -1, 3)"#,
    ] {
        let output = draw(source, 80, false);
        assert!(text(&output).contains("gen-ui:"), "{source}");
        assert!(output.buttons.is_empty());
    }
}

#[test]
fn callouts_use_terminal_safe_text_and_bound_large_content() {
    let shown = text(&draw(
        r#"root = Callout("Note", "x\u001b\u202ey\nz")"#,
        20,
        false,
    ));
    assert!(shown.contains("x�y") && shown.contains("│ z"), "{shown}");
    assert!(!shown.contains(['\u{1b}', '\u{202e}']));
    let long = format!(r#"root = Callout("!", "{}")"#, "x".repeat(4097));
    assert!(text(&draw(&long, 80, false)).contains("rendering limit"));
    let wide = text(&draw(r#"root = Text("例")"#, 1, false));
    assert_eq!(wide, "…");
}

#[test]
fn measurements_move_to_the_next_line_intact() {
    let output = draw(r#"root = Text("同一批 200 请求")"#, 8, false);
    assert_eq!(text(&output), "同一批 \n200 请求");
}

#[test]
fn a_fraction_fitting_on_one_line_never_breaks_at_the_slash() {
    for width in 5..=18 {
        let shown = text(&draw(r#"root = Progress("", 36, 48)"#, width, false));
        assert!(shown.contains("36/48"), "width={width}: {shown}");
    }
}

#[test]
fn paired_cards_stack_before_their_content_becomes_cramped() {
    let source = r#"root = Stack([
        Card([Text("本地沙盒")], "dev"),
        Card([Text("需要人工审批")], "prod")
    ], "row")"#;
    for (width, together) in [(40, false), (49, false), (50, true), (80, true)] {
        let shown = text(&draw(source, width, false));
        assert!(
            shown.contains("本地沙盒") && shown.contains("需要人工审批"),
            "{shown}"
        );
        assert_eq!(
            shown
                .lines()
                .any(|l| l.contains("dev") && l.contains("prod")),
            together,
            "{shown}"
        );
    }
}
