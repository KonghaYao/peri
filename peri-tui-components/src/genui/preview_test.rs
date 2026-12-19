use super::stable_prefix;
use crate::genui::{library, render};
use crate::markdown::GenUiSegment;

fn preview(source: &str) -> String {
    let segment = GenUiSegment::parse(source.into(), true, library::library().unwrap());
    assert_eq!(segment.source, source);
    render(&segment, 80, &peri_theme::builtin::dark_theme(), None)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<String>()
}

#[test]
fn wait_for_the_real_denominator_even_across_digit_boundaries() {
    let start = r#"root = Stack([Text("ready"), "#;
    let progress = r#"Progress("回归", 36, 48)"#;
    for (i, _) in progress.char_indices().skip("Progress".len() + 1) {
        let shown = preview(&format!("{start}{}", &progress[..i]));
        assert!(shown.contains("ready"), "{i}: {shown}");
        assert!(
            !shown.contains(['%', '/']) && !shown.contains("gen-ui:"),
            "{i}: {shown}"
        );
    }
    assert!(preview(&format!("{start}{progress}, Text(\"")).contains("75%  36/48"));
    // A fully closed two-argument call still uses the original percent scale.
    assert!(preview(r#"root = Progress("旧", 36)"#).contains("36%  36/100"));
}

#[test]
fn truncated_literals_cannot_publish_a_false_measurement() {
    for (source, keep, pending) in [
        (
            r#"root = Changes([{label:"a",before:"3",after:"7"}, {label:"b",before:"940 ms",after:"62"#,
            "3 → 7",
            "62",
        ),
        (
            r#"root = Table(["id","MiB"], [["old",312],["new",33"#,
            "312",
            "33",
        ),
        (
            r#"root = BarChart([{label:"first", value:8}, {label:"second", value:15"#,
            "first",
            "second",
        ),
        (r#"root = Sparkline([17, 3"#, "17", "3"),
        (
            r#"root = KeyValue([{key:"id",value:7},{key:"price",value:60"#,
            "id",
            "60",
        ),
    ] {
        let shown = preview(source);
        assert!(
            shown.contains(keep) && !shown.contains(pending) && !shown.contains("gen-ui:"),
            "{source}: {shown}"
        );
    }
}

#[test]
fn quoted_delimiters_comments_and_ordinary_text_do_not_end_a_record() {
    let prefix =
        "root = Stack([Text(\"Progress(\"), Changes ([{label:'a', before:'}\\\'', after:'ok'},";
    let source = format!("{prefix} // ])\n{{label:\"#)]\", before:'a', after:'b,}}'");
    assert_eq!(stable_prefix(&source), prefix);
    let text = "root = Stack([Text(\"price 31";
    assert_eq!(stable_prefix(text), text);
}
