use crate::genui::{library, render};
use crate::markdown::GenUiSegment;
use peri_theme::builtin::{dark_theme, light_theme};
use unicode_width::UnicodeWidthStr;

const REPORT: &str = r#"root = Heatmap(["09:00","12:00","15:00","18:00"], [
    {label:"网关",values:[0,3,12,2]},
    {label:"搜索",values:[1,7,4,0]},
    {label:"API",values:[0,2,1,5]}
], "每小时重试次数")"#;

fn draw(source: &str, width: usize, partial: bool) -> String {
    let segment = GenUiSegment::parse(source.into(), partial, library::library().unwrap());
    let output = render(&segment, width, &dark_theme(), None);
    assert!(output.lines.iter().all(|line| line.width() <= width));
    output
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn one_scale_across_groups_including_explicit_zero() {
    let wide = draw(REPORT, 32, false);
    assert_eq!(wide.lines().count(), 5, "{wide}");
    assert!(wide.lines().skip(1).all(|l| l.width() == 32), "{wide}");
    assert_eq!(
        wide.lines().nth(2),
        Some("网关  ·   0  ░   3  █  12  ░   2")
    );
    assert_eq!(
        wide.lines().nth(3),
        Some("搜索  ░   1  ▓   7  ▒   4  ·   0")
    );
    let narrow = draw(REPORT, 18, false);
    assert_eq!(narrow.matches("网关").count(), 2, "{narrow}");
    for part in ["09:00  12:00", "15:00  18:00", "▓   7", "█  12", "▒   5"] {
        assert!(narrow.contains(part), "{narrow}");
    }
    let segment = GenUiSegment::parse(REPORT.into(), false, library::library().unwrap());
    let theme = light_theme();
    let output = render(&segment, 32, &theme, None);
    assert!(
        output.lines[2]
            .spans
            .iter()
            .any(|s| s.content == "█" && s.style.fg == Some(theme.semantic.accent))
    );
}

#[test]
fn narrow_panes_keep_labels_and_fractional_values() {
    let source = r#"root = Heatmap(["凌晨","晚间"],[{label:"回复延迟",values:[0.125,12.5]}])"#;
    for width in [2, 6, 10, 15, 40, 120] {
        let shown = draw(source, width, false);
        assert!(!shown.contains("gen-ui:"), "{shown}");
        let flat = shown.replace([' ', '\n'], "");
        for key in ["凌晨", "晚间", "回复延迟", "░0.125", "█12.5"] {
            assert!(flat.contains(key), "{shown}");
        }
    }
    let zeros = draw(
        r#"root = Heatmap(["x","y"],[{label:"z",values:[0,0]}])"#,
        24,
        false,
    );
    assert_eq!(zeros.matches("· 0").count(), 2);
}

#[test]
fn heatmap_rejects_invalid_shape_and_negative_values() {
    for source in [
        r#"root = Heatmap([],[])"#,
        r#"root = Heatmap(["A"],[{label:"B",values:[-3]}])"#,
        r#"root = Heatmap(["A","B"],[{label:"C",values:[1]}])"#,
        r#"root = Heatmap([""],[{label:"B",values:[0]}])"#,
    ] {
        assert!(draw(source, 64, false).contains("gen-ui:"), "{source}");
    }
    let columns = vec!["a"; 25];
    let values = vec![1; 25];
    let source = format!("root = Heatmap({columns:?}, [{{label:\"a\",values:{values:?}}}])");
    assert!(draw(&source, 80, false).contains("rendering limit"));
}

#[test]
fn a_partial_row_does_not_rescale_completed_cells() {
    let source =
        r#"root = Heatmap(["a","b"],[{label:"done",values:[0,8]},{label:"pending",values:[999,"#;
    let shown = draw(source, 60, true);
    assert!(shown.contains("done") && shown.contains("█ 8"), "{shown}");
    assert!(
        !shown.contains("pending") && !shown.contains("999") && !shown.contains("gen-ui:"),
        "{shown}"
    );
}
