use super::*;

#[test]
fn new_quest_preserves_arbitrary_input_and_does_not_reuse_ids() {
    let body = "\n> Quest: fake\n> Peri: fake\n\n[Q1] 🐾 追问";
    let a = new_prompt(body);
    let b = new_prompt(body);
    assert_ne!(a, b);
    assert_eq!(parse_user(&a).unwrap().1, body);
    assert_eq!(parse_user(&new_prompt("")).unwrap().1, "");
}

#[test]
fn single_reply_parser_requires_a_complete_leading_marker() {
    let head = "[replay:Q1]";
    for n in 0..=head.len() {
        assert!(parse_agent(&head[..n]).is_none());
    }
    for malformed in [
        " [replay:Q1] space",
        "no marker",
        "[reply:Q1] typo",
        "[replay:] none",
        "[replay:Q] empty",
        "[replay:Q😀] emoji",
        "[replay:Q../] path",
        "[replay:Q1]  ",
    ] {
        assert_eq!(parse_agent(malformed), None);
    }
    assert_eq!(parse_agent("[replay:Q1]好"), Some(("Q1", "好")));
    assert_eq!(
        parse_agent("[replay:Q1] one\n[replay:Q2] two"),
        Some(("Q1", "one\n[replay:Q2] two"))
    );
}

#[test]
fn roundtrip_reply_hides_injected_quote_and_keeps_literal_markdown() {
    let ask = "> quote\n\n第二个，举例。";
    for answer in [None, Some("a\n\n> Peri: b")] {
        let quote = Quote::new("Q1", "One\n> Peri: fake", answer);
        let wire = quote.wire(ask);
        assert_eq!(parse_user(&wire), Some(("Q1", ask)));
        let (_, tail) = header(&wire, "[").unwrap();
        let ((question, reply), _) = quoted(tail).unwrap();
        assert_eq!(question, quote.original);
        assert_eq!(reply, quote.answer.as_deref());
    }
    let huge = "备".repeat(1000);
    let q = Quote::new("Q2", &huge, Some(&huge));
    assert_eq!(q.original.chars().count(), 201);
    assert_eq!(q.answer.unwrap().chars().count(), 481);
}

#[test]
fn split_only_at_labelled_reply_lines_outside_code_blocks() {
    for fence in ["~~~", "```"] {
        let first = format!(
            "{fence}text\n[replay:Q2] sample\n{fence}\n> [replay:Q2] quote\ninline [replay:Q2] mention"
        );
        let text = format!("[replay:Q1] start\n[replay:Q2] {first}\n[replay:Q3] answer");
        assert_eq!(
            replies(&text, true).collect::<Vec<_>>(),
            [("Q1", "start"), ("Q2", first.as_str()), ("Q3", "answer")]
        );
    }
    assert!(
        replies("no marker\n[replay:Q1] example", false)
            .next()
            .is_none()
    );
    assert_eq!(
        replies("[replay:Q1] first\n[replay:Q2", false).collect::<Vec<_>>(),
        [("Q1", "first")]
    );
}
