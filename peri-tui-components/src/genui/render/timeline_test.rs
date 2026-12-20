use super::render;
use crate::genui::{GenUiRender, library};
use crate::markdown::GenUiSegment;
use serde_json::{Value, json};
use unicode_width::UnicodeWidthStr;

const CI: &str = r#"root = Timeline([
    {label:"编译",start:0,end:12},
    {label:"并行测试",start:6,end:18},
    {label:"打包",start:18,end:24}
], "CI 阶段 · 秒")"#;

fn text(output: &GenUiRender, width: usize) -> String {
    assert!(
        output.lines.iter().all(|line| line.width() <= width),
        "{output:?}"
    );
    output
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn draw(props: Value, width: usize, partial: bool) -> String {
    let theme = peri_theme::builtin::dark_theme();
    text(
        &render(props.as_object().unwrap(), width, &theme, partial),
        width,
    )
}

#[test]
fn shared_axis_shows_overlap_without_merging_adjacent_stages() {
    let segment = GenUiSegment::parse(CI.into(), false, library::library().unwrap());
    assert!(
        segment.parsed.errors.is_empty(),
        "{:?}",
        segment.parsed.errors
    );
    for theme in [
        peri_theme::builtin::light_theme(),
        peri_theme::builtin::dark_theme(),
    ] {
        for width in [32, 40, 80, 120] {
            let output = crate::genui::render(&segment, width, &theme, None);
            let shown = text(&output, width);
            assert_eq!(output.lines.len(), 5, "{shown}");
            assert!(shown.starts_with("CI 阶段 · 秒\n"));
            let activity = |line: &str| {
                let (prefix, _) = line.split_once('━').unwrap();
                let start = prefix.width();
                (start, start + line.matches('━').count())
            };
            let rows = shown.lines().skip(2).collect::<Vec<_>>();
            let (a, b) = activity(rows[0]);
            let (c, d) = activity(rows[1]);
            let (e, f) = activity(rows[2]);
            assert!(a < c && c < b && b < d && d == e && e < f, "{shown}");
            assert!(
                rows[0].ends_with("0–12")
                    && rows[1].ends_with("6–18")
                    && rows[2].ends_with("18–24")
            );
            assert_eq!(a, "并行测试  ".width());
            assert_eq!(output.lines[1].width(), f);
            for line in &output.lines[2..] {
                let bar = line
                    .spans
                    .iter()
                    .find(|span| span.content.contains('━'))
                    .unwrap();
                assert_eq!(bar.style.fg, Some(theme.semantic.accent));
            }
        }
    }
}

#[test]
fn narrow_or_stacked_rows_keep_decimals_signed_offsets_and_graphemes() {
    let props = json!({"title":"相对时间 · ms","items":[
        {"label":"启动 👩‍💻 é", "start": -12.375, "end": 0.125},
        {"label":"模型加载", "start": 0.125, "end": 109}
    ]});
    for width in [0, 1, 2, 6, 12, 24, 40, 80] {
        let shown = draw(props.clone(), width, false);
        if width >= 2 {
            let compact = shown.replace([' ', '\n'], "");
            for token in [
                "相对时间·ms",
                "启动👩‍💻é",
                "模型加载",
                "-12.375–0.125",
                "0.125–109",
            ] {
                assert!(compact.contains(token), "{width}: {shown}");
            }
            assert_eq!(shown.contains('━'), width >= 12);
        }
    }
}

#[test]
fn partial_input_keeps_completed_intervals_and_never_guesses_an_endpoint() {
    let props = json!({"items":[{"label":"A", "start": 2, "end": 8},{"label":"B", "start": 7}]});
    let shown = draw(props.clone(), 40, true);
    assert!(shown.contains("2–8") && !shown.contains('B') && !shown.contains("gen-ui:"));
    assert!(draw(props, 40, false).contains("gen-ui:"));
    assert!(draw(json!({"items":[]}), 40, true).is_empty());
}

#[test]
fn invalid_intervals_fail_explicitly_and_labels_are_bounded_and_safe() {
    let row = json!({"label":"\u{001b}a\u{202e}b","start":1,"end":2});
    let shown = draw(json!({"items":[row.clone()]}), 40, false);
    assert!(shown.contains("a�b") && !shown.contains(['\u{001b}', '\u{202e}']));
    for props in [
        json!({"items":[]}),
        json!({"items":[{"label":" ","start":1,"end":2}]}),
        json!({"items":[{"label":"a","start":1,"end":1}]}),
        json!({"items":[{"label":"a","start":2,"end":1}]}),
        json!({"items":[{"label":"a","start":null,"end":3}]}),
        json!({"items":[{"label":"a","start":1,"end":"NaN"}]}),
        json!({"items":vec![row.clone();65]}),
        json!({"items":[row],"title":"x".repeat(16385)}),
    ] {
        let shown = draw(props, 40, false);
        assert!(shown.contains("gen-ui:"), "{shown}");
    }
}

#[test]
fn tiny_intervals_remain_visible_even_at_the_last_cell() {
    let shown = draw(
        json!({"items":[
            {"label":"A","start":0,"end":1},
            {"label":"B","start":99999,"end":100000}
        ]}),
        40,
        false,
    );
    assert_eq!(shown.matches('│').count(), 2, "{shown}");
    assert!(shown.contains("99999–100000"));
    let extremes = draw(
        json!({"items":[{"label":"full","start":-1e308, "end":1e308}]}),
        80,
        false,
    );
    assert!(extremes.contains("full") && !extremes.contains('━'));
}
