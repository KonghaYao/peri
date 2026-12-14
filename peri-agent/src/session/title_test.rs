use super::*;

#[test]
fn seed_ignores_acknowledgments_and_keeps_the_users_request_after_a_long_paste() {
    assert_eq!(seed(&MessageContent::Text("好的！".into())), None);
    assert_eq!(seed(&MessageContent::Text("/compact".into())), None);
    assert_eq!(seed(&MessageContent::Text("/mcp/mcp".into())), None);
    assert_eq!(seed(&MessageContent::Text("/mcp/mcp list".into())), None);
    assert_eq!(seed(&MessageContent::Text("/model gpt-4".into())), None);
    assert_eq!(
        seed(&MessageContent::Raw(vec![
            serde_json::json!({"type":"image"})
        ])),
        None
    );
    let mixed = MessageContent::Raw(vec![
        serde_json::json!({"type":"provider_state","text":"internal"}),
        serde_json::json!({"type":"image","data":"opaque"}),
        serde_json::json!({"type":"input_text","text":"Fix CSV export"}),
    ]);
    assert_eq!(seed(&mixed).as_deref(), Some("Fix CSV export"));
    let long = format!("请参考以下日志\n{}\n排查滚动卡顿", "慢".repeat(20_000));
    let input = seed(&MessageContent::Text(long)).unwrap();
    assert!(input.starts_with("请参考以下日志") && input.ends_with("排查滚动卡顿"));
    assert!(input.chars().count() <= 1027);
}

#[test]
fn only_completed_title_objects_with_grounded_identifiers_can_be_saved() {
    assert!(tickets("Use #2563eb for the toolbar").is_empty());
    let subject = "看一下 https://github.com/example/repo/issues/509 为什么恢复后滚动卡顿";
    assert_eq!(
        parse(r##"{"title":"排查滚动卡顿"}"##, subject).as_deref(),
        Some("#509 排查滚动卡顿")
    );
    assert_eq!(parse(r##"{"title":"排查 #590 滚动卡顿"}"##, subject), None);
    assert_eq!(parse(r#"{"title":"开始"}"#, "从那里开始"), None);
    for response in [
        "",
        "here is your title",
        r#"{"title":null}"#,
        r#"{"title":"line\nnext"}"#,
        r#"{"title":"extra","action":"rename"}"#,
        r#"{"title":"<peri:title>bad"}"#,
        r#"{"title":"Debug scrolling"}"#,
    ] {
        assert_eq!(parse(response, subject), None, "{response}");
    }
    let too_long = serde_json::json!({"title": "界".repeat(49)}).to_string();
    assert!(parse(&too_long, subject).is_none());
}

#[test]
fn request_contains_only_the_title_prompt_and_bounded_user_text() {
    let request = request("Why is src/queue.rs hanging?");
    assert_eq!(request.messages.len(), 2);
    assert!(request.tools.is_empty());
    assert_eq!(request.max_tokens, Some(192));
    assert!(request.messages[0]
        .text_content()
        .unwrap()
        .contains("in English"));
    assert_eq!(
        request.messages[1].text_content().as_deref(),
        Some("Why is src/queue.rs hanging?")
    );
}

#[test]
fn explicit_plans_remain_plans_and_vague_followups_stay_unnamed() {
    assert!(seed(&MessageContent::text("Could you look at that again?")).is_none());
    assert_eq!(
        parse(
            r#"{"title":"Export archived sessions"}"#,
            "Draft a plan to export archived sessions"
        )
        .as_deref(),
        Some("Plan: Export archived sessions")
    );
    assert_eq!(
        parse(r#"{"title":"改进日志导出"}"#, "请规划日志导出").as_deref(),
        Some("改进日志导出方案")
    );
}

#[test]
fn fallback_title_is_normalized_bounded_and_never_empty() {
    assert_eq!(
        fallback(&MessageContent::Text("  排查\n\t滚动   卡顿  ".into())),
        "排查 滚动 卡顿"
    );
    assert_eq!(
        fallback(&MessageContent::Text("/mcp/mcp".into())),
        "/mcp/mcp"
    );
    assert_eq!(fallback(&MessageContent::Text("hello".into())), "hello");
    let attachment_only = MessageContent::Raw(vec![serde_json::json!({"type":"image"})]);
    assert!(!fallback(&attachment_only).is_empty());
    let long = format!("请排查 {}", "慢".repeat(100));
    let title = fallback(&MessageContent::Text(long));
    assert_eq!(title.chars().count(), MAX_TITLE);
    assert!(title.ends_with('…') && title.starts_with("请排查 "));
    assert_eq!(
        fallback(&MessageContent::Blocks(vec![ContentBlock::Text {
            text: "Fix CSV export".into(),
        }])),
        "Fix CSV export"
    );
}

#[test]
fn parse_accepts_json_inside_markdown_fences() {
    let subject = "看一下 https://github.com/example/repo/issues/509 为什么恢复后滚动卡顿";
    for response in [
        "```json\n{\"title\":\"排查滚动卡顿\"}\n```",
        "```JSON\n{\"title\":\"排查滚动卡顿\"}\n```",
        "```\n{\"title\":\"排查滚动卡顿\"}\n```",
        "```json {\"title\":\"排查滚动卡顿\"}```",
        "`{\"title\":\"排查滚动卡顿\"}`",
        "  ` {\"title\":\"排查滚动卡顿\"} `  ",
    ] {
        assert_eq!(
            parse(response, subject).as_deref(),
            Some("#509 排查滚动卡顿"),
            "{response}"
        );
    }
    assert_eq!(
        parse("```text\n{\"title\":\"排查滚动卡顿\"}\n```", subject),
        None
    );
    assert_eq!(
        parse("`{\"title\":\"排查 `滚动` 卡顿\"}`", subject),
        None,
        "single-backtick stripping must not weaken title validation"
    );
    assert_eq!(
        parse("``{\"title\":\"排查滚动卡顿\"}``", subject),
        None,
        "only one enclosing backtick pair is unwrapped"
    );
}
