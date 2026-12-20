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

#[test]
fn chart_items_survive_an_unfinished_title_and_fractional_max() {
    let items = r#"root = BarChart([{label:"A", value:0.5}]"#;
    let args = r#", "ms", 0.8)"#;
    for (i, _) in args.char_indices() {
        let source = format!("{items}{}", &args[..i]);
        let shown = preview(&source);
        assert!(
            shown.contains('A') && shown.contains("0.5") && !shown.contains("gen-ui:"),
            "{source}: {shown}"
        );
    }
    let completed = preview(&format!("{items}{args}"));
    assert!(
        completed.contains("ms") && !completed.contains("gen-ui:"),
        "{completed}"
    );
    let invalid = preview(&format!(r#"{items}, "ms", 0)"#));
    assert!(
        invalid.contains("bar chart max must be a positive number"),
        "{invalid}"
    );
}

#[test]
fn postfix_expressions_wait_for_an_array_separator() {
    let start = "root = Sparkline([17,";
    for expr in ["[30][0] + 4", "{amount:30}.amount + 4"] {
        for (i, _) in expr
            .char_indices()
            .chain(std::iter::once((expr.len(), ' ')))
        {
            let source = format!("{start} {}", &expr[..i]);
            assert_eq!(stable_prefix(&source), start);
        }
        let pending = preview(&format!("{start} {expr}"));
        assert!(
            pending.contains("17") && !pending.contains("30"),
            "{pending}"
        );
        for tail in [",", "]", "])"] {
            let shown = preview(&format!("{start} {expr}{tail}"));
            assert!(
                shown.contains("34") && !shown.contains("gen-ui:"),
                "{shown}"
            );
        }
    }
}

#[test]
fn comments_and_nested_max_expressions_cannot_move_the_cutoff() {
    let stable = "root = BarChart // )\n( # ]\n [{label:'A', value:0.5}], 'a,)]',";
    for tail in [" 0", " [0, 1][0]", " (0 + 1)", " # )\n 0.", " // ]\n 0.8"] {
        assert_eq!(stable_prefix(&format!("{stable}{tail}")), stable);
    }
    let table = r#"root = Table(["id","MiB"], [["old",312],["new",338]]"#;
    assert_eq!(
        stable_prefix(&format!(r#"{table}, "part"#)),
        format!("{table},")
    );
}

#[test]
fn named_samples_wait_for_the_same_boundary_as_inline_values() {
    for name in ["samples", "$samples"] {
        let start = format!("root = Sparkline({name})\n{name} = [17,");
        for tail in [" 3", " 34", " [30, 12][0] + 4"] {
            let source = format!("{start}{tail}");
            assert_eq!(stable_prefix(&source), start);
            let shown = preview(&source);
            assert!(
                shown.contains("17") && !shown.contains('3'),
                "{source}: {shown}"
            );
        }
        let complete = format!("{start} 34]");
        assert!(preview(&complete).contains("34"), "{complete}");
        assert_eq!(
            stable_prefix(&format!("{complete}\nroot2 = Text(\"hi")),
            format!("{complete}\nroot2 = Text(\"hi")
        );
    }
    let source = "root = Table(['id','MiB'], rows)\nrows = [['old', 312], ['new',33";
    let shown = preview(source);
    assert!(shown.contains("312") && !shown.contains("new"), "{shown}");
}

#[test]
fn named_denominator_waits_for_a_complete_numeric_statement() {
    for name in ["total", "$total"] {
        let start = format!(
            r#"root = Stack([Text("ready"), Progress("run", 3, {name})])
{name} = "#
        );
        for tail in ["", "4", "48", "4.8", "4.8e1"] {
            let shown = preview(&format!("{start}{tail}"));
            assert!(
                shown.contains("ready") && !shown.contains('%') && !shown.contains("gen-ui:"),
                "{name} {tail}: {shown}"
            );
        }
        for tail in ["48\n", "48 # known", "48\nnext = 2"] {
            let shown = preview(&format!("{start}{tail}"));
            assert!(shown.contains("3/48"), "{name} {tail}: {shown}");
        }
    }
}
