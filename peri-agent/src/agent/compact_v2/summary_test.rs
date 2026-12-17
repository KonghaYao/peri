use crate::agent::compact_v2::full::summary::SummaryStep;
use crate::error::AgentError;
use crate::error::AgentResult;
use peri_acp_types::error::SummaryRecoveryReason;
use peri_model::ContentBlock;
use peri_model::ModelMessage;
use peri_model::ModelResponse;
use peri_model::StopReason;

fn response(text: &str, stop_reason: StopReason) -> ModelResponse {
    ModelResponse::try_new(ModelMessage::assistant_text(text), stop_reason, None, None)
        .expect("the try new fixture result is required for this assertion")
}

fn classify(text: &str, stop_reason: StopReason) -> AgentResult<SummaryStep> {
    crate::agent::compact_v2::full::summary::classify_summary_step(&response(text, stop_reason), "")
}

fn completed(step: SummaryStep) -> String {
    match step {
        SummaryStep::Complete(text) => text,
        other => panic!("期望可提交摘要，实际 {other:?}"),
    }
}

fn draft(step: SummaryStep) -> (String, SummaryRecoveryReason) {
    match step {
        SummaryStep::Draft { chunk, reason } => (chunk, reason),
        other => panic!("期望可回填草稿，实际 {other:?}"),
    }
}

fn empty_reason(step: SummaryStep) -> SummaryRecoveryReason {
    match step {
        SummaryStep::Empty { reason } => reason,
        other => panic!("期望空响应分类，实际 {other:?}"),
    }
}

// ─── 完整摘要与跨片段闭合 ────────────────────────────────────────────────────────

#[test]
fn classify_accepts_closed_summary_even_at_output_limit() {
    for stop_reason in [StopReason::EndTurn, StopReason::MaxTokens] {
        let text = completed(
            classify("<summary>complete</summary>", stop_reason)
                .expect("the classify fixture result is required for this assertion"),
        );
        assert!(text.ends_with("complete"));
    }
}

#[test]
fn classify_completes_across_responses_without_inserting_separators() {
    // 夹具同时覆盖正文 Unicode 与跨响应拆开的控制标签。
    let first = classify("<sum", StopReason::MaxTokens)
        .expect("the classify fixture result is required for this assertion");
    let (chunk, reason) = draft(first);
    assert_eq!(chunk, "<sum");
    assert_eq!(reason, SummaryRecoveryReason::OutputLimitTruncated);
    let step = crate::agent::compact_v2::full::summary::classify_summary_step(
        &response("mary>保留决策。</summary>", StopReason::EndTurn),
        &chunk,
    )
    .expect("the classify summary step fixture result is required for this assertion");
    assert!(completed(step).ends_with("保留决策。"));
}

#[test]
fn classify_prefers_the_summary_closed_by_the_current_response() {
    // 模型改写全文时以本次闭合的摘要为准，不与先前片段拼接。
    let step = crate::agent::compact_v2::full::summary::classify_summary_step(
        &response("<summary>full rewrite</summary>", StopReason::MaxTokens),
        "<summary>stale draft",
    )
    .expect("the classify summary step fixture result is required for this assertion");
    let text = completed(step);
    assert!(text.ends_with("full rewrite"));
    assert!(!text.contains("stale draft"));
}

#[test]
fn classify_accepts_plain_text_summary_without_control_tags() {
    let text = completed(
        classify("plain summary text", StopReason::EndTurn)
            .expect("the classify fixture result is required for this assertion"),
    );
    assert!(text.ends_with("plain summary text"));
}

#[test]
fn classify_collapses_repeated_blank_lines() {
    let text = completed(
        classify("line1\n\n\n\n\nline2", StopReason::EndTurn)
            .expect("the classify fixture result is required for this assertion"),
    );
    assert!(text.ends_with("line1\n\nline2"), "应折叠连续空行：{text}");
}

// ─── 未完成：可回填草稿 ─────────────────────────────────────────────────────────

#[test]
fn classify_keeps_truncated_body_as_draft() {
    let (chunk, reason) = draft(
        classify("<summary>first", StopReason::MaxTokens)
            .expect("the classify fixture result is required for this assertion"),
    );
    assert_eq!(chunk, "<summary>first");
    assert_eq!(reason, SummaryRecoveryReason::OutputLimitTruncated);
}

#[test]
fn classify_does_not_treat_unfinished_end_turn_as_output_limit() {
    for (text, accumulated) in [("<summary>first", ""), (" second", "<summary>first")] {
        let (chunk, reason) = draft(
            crate::agent::compact_v2::full::summary::classify_summary_step(
                &response(text, StopReason::EndTurn),
                accumulated,
            )
            .expect("the classify summary step fixture result is required for this assertion"),
        );
        assert_eq!(chunk, text);
        assert_eq!(
            reason,
            SummaryRecoveryReason::UnclosedSummary,
            "EndTurn 未闭合不是输出上限截断：{text}"
        );
    }
}

#[test]
fn classify_resumes_an_unclosed_draft_without_restarting_it() {
    // 一次 EndTurn 未闭合后仍可在剩余预算内补全，不立即返回协议错误。
    let (first_chunk, _) = draft(
        classify("<summary>first", StopReason::MaxTokens)
            .expect("the classify fixture result is required for this assertion"),
    );
    let step = crate::agent::compact_v2::full::summary::classify_summary_step(
        &response(" second</summary>", StopReason::EndTurn),
        &first_chunk,
    )
    .expect("the classify summary step fixture result is required for this assertion");
    assert!(completed(step).ends_with("first second"));
}

// ─── 空响应 ────────────────────────────────────────────────────────────────────

#[test]
fn classify_reports_empty_response_for_blank_or_hidden_only_output() {
    for (text, stop_reason) in [
        ("", StopReason::MaxTokens),
        ("   ", StopReason::MaxTokens),
        ("<analysis>thinking only</analysis>", StopReason::EndTurn),
        ("<analysis>thinking only</analysis>", StopReason::MaxTokens),
        (
            "<thinking><summary>hidden</summary></thinking>",
            StopReason::MaxTokens,
        ),
        (
            "<think><summary>hidden</summary></think>",
            StopReason::EndTurn,
        ),
        ("<summary>   </summary>", StopReason::MaxTokens),
    ] {
        let reason = empty_reason(
            classify(text, stop_reason)
                .expect("the classify fixture result is required for this assertion"),
        );
        assert_eq!(reason, SummaryRecoveryReason::EmptyResponse, "{text}");
    }
}

#[test]
fn classify_never_exposes_hidden_reasoning_as_summary_text() {
    let response = ModelResponse::try_new(
        ModelMessage::assistant(
            vec![
                ContentBlock::reasoning("SECRET"),
                ContentBlock::text("<summary>first"),
            ],
            vec![],
        ),
        StopReason::MaxTokens,
        None,
        None,
    )
    .expect("the try new fixture result is required for this assertion");
    let (chunk, _) = draft(
        crate::agent::compact_v2::full::summary::classify_summary_step(&response, "")
            .expect("the classify summary step fixture result is required for this assertion"),
    );
    assert!(!chunk.contains("SECRET"));
    assert!(chunk.contains("first"));
}

#[test]
fn classify_does_not_accept_a_closing_tag_that_only_exists_in_reasoning() {
    let response = ModelResponse::try_new(
        ModelMessage::assistant(
            vec![ContentBlock::reasoning("<summary>hidden</summary>")],
            vec![],
        ),
        StopReason::EndTurn,
        None,
        None,
    )
    .expect("the try new fixture result is required for this assertion");
    let step = crate::agent::compact_v2::full::summary::classify_summary_step(&response, "")
        .expect("the classify summary step fixture result is required for this assertion");
    assert_eq!(
        empty_reason(step),
        SummaryRecoveryReason::EmptyResponse,
        "reasoning 里的闭合标签不能当作有效完成"
    );
}

// ─── 不可恢复的协议错误 ─────────────────────────────────────────────────────────

#[test]
fn classify_rejects_tool_calls_in_either_response() {
    let tool_response = ModelResponse::try_new(
        ModelMessage::assistant(
            vec![ContentBlock::text("<summary>unsafe</summary>")],
            vec![peri_model::ToolCall::new(
                "call",
                "Bash",
                peri_model::JsonObject::default(),
            )],
        ),
        StopReason::MaxTokens,
        None,
        None,
    )
    .expect("the try new fixture result is required for this assertion");
    assert!(matches!(
        crate::agent::compact_v2::full::summary::classify_summary_step(&tool_response, ""),
        Err(AgentError::CompactIncompleteResponse {
            stop_reason: StopReason::ToolUse
        })
    ));
    assert!(matches!(
        crate::agent::compact_v2::full::summary::classify_summary_step(
            &tool_response,
            "<summary>first"
        ),
        Err(AgentError::CompactIncompleteResponse {
            stop_reason: StopReason::ToolUse
        })
    ));
}

#[test]
fn classify_rejects_unbalanced_control_tags() {
    for text in ["</analysis>", "<analysis>private</thinking>"] {
        assert!(
            matches!(
                classify(text, StopReason::MaxTokens),
                Err(AgentError::CompactIncompleteResponse {
                    stop_reason: StopReason::MaxTokens
                })
            ),
            "控制标签不成对是协议错误：{text}"
        );
    }
}

#[test]
fn classify_rejects_abnormal_stop_reasons() {
    let stop_reason = StopReason::Other {
        value: "content_filtered".into(),
    };
    assert!(matches!(
        classify("<summary>unsafe</summary>", stop_reason),
        Err(AgentError::CompactIncompleteResponse {
            stop_reason: StopReason::Other { .. }
        })
    ));
}

// ─── 思考块过滤（原 postprocess 用例）────────────────────────────────────────────

#[test]
fn classify_strips_analysis_and_extracts_the_summary_body() {
    let text = completed(
        classify(
            "<analysis>some analysis</analysis><summary>the summary</summary>",
            StopReason::EndTurn,
        )
        .expect("the classify fixture result is required for this assertion"),
    );
    assert!(text.ends_with("the summary"));
    assert!(!text.contains("<analysis>"));
    assert!(!text.contains("some analysis"));
}

#[test]
fn classify_drops_text_outside_the_summary_tags() {
    let text = completed(
        classify(
            "prefix text <summary>real summary content</summary> suffix",
            StopReason::EndTurn,
        )
        .expect("the classify fixture result is required for this assertion"),
    );
    assert!(text.ends_with("real summary content"));
    assert!(!text.contains("<summary>"));
    assert!(!text.contains("prefix text"));
    assert!(!text.contains("suffix"));
}

#[test]
fn classify_keeps_body_after_nested_reasoning() {
    let text = completed(
        classify(
            "<thinking>hidden <analysis>nested hidden</analysis></thinking><summary>保留结论与 analysis 方法。</summary><analysis>unfinished tail",
            StopReason::EndTurn,
        )
        .expect("the classify fixture result is required for this assertion"),
    );
    assert!(text.ends_with("保留结论与 analysis 方法。"));
    assert!(!text.contains("hidden"));
    assert!(!text.contains("unfinished"));
}

#[test]
fn classify_preserves_plain_text_and_similar_tag_names() {
    let body = "analysis and thinking are ordinary words; <analysis_notes>保留正文</analysis_notes> &lt;analysis&gt;";
    let text = completed(
        classify(body, StopReason::EndTurn)
            .expect("the classify fixture result is required for this assertion"),
    );
    assert!(text.ends_with(body), "只识别精确控制标签，不剥除相近正文");
}

#[test]
fn skill_recovery_appends_missing_tool_and_marker_names_once() {
    use peri_acp_types::messages::{BaseMessage, ToolCallRequest};

    let marker = BaseMessage::system("[激活的 Skill 指令: /skills/alpha/SKILL.md]\nbody");
    let ai = BaseMessage::ai_with_tool_calls(
        "loading another skill",
        vec![ToolCallRequest::new(
            "call-1",
            "SkillTool",
            serde_json::json!({ "skill_name": "beta" }),
        )],
    );
    let names = super::merged_skill_names(
        crate::agent::compact_v2::full::extract_skill_names(&[marker]),
        crate::agent::compact_v2::full::extract_skill_tool_names(&[ai]),
    );
    assert_eq!(
        names,
        vec!["/skills/alpha/SKILL.md".to_owned(), "beta".to_owned()]
    );

    let summary = "## Recovery resources\n- SkillTool(\"/skills/alpha/SKILL.md\")".to_owned();
    let out = super::ensure_skill_recovery(summary, &names, &[]);
    assert!(out.contains("SkillTool(\"beta\")"));
    assert_eq!(
        out.matches("SkillTool(\"/skills/alpha/SKILL.md\")").count(),
        1
    );
    assert_eq!(super::ensure_skill_recovery(out.clone(), &names, &[]), out);
}

#[test]
fn skill_recovery_recognizes_plain_names_and_leaves_empty_summaries_alone() {
    let summary = "Recovery: reload multitask before delegating".to_owned();
    assert_eq!(
        super::ensure_skill_recovery(summary.clone(), &["multitask".to_owned()], &[]),
        summary
    );
    let untouched = "no skills here".to_owned();
    assert_eq!(
        super::ensure_skill_recovery(untouched.clone(), &[], &[]),
        untouched
    );
}

#[test]
fn skill_recovery_separates_historical_inventory_from_reload_obligations() {
    let out = super::ensure_skill_recovery(
        "## Recovery resources\n- SkillTool(\"alpha\")".to_owned(),
        &["alpha".to_owned()],
        &["alpha".to_owned(), "beta".to_owned()],
    );
    assert_eq!(out.matches("SkillTool(\"alpha\")").count(), 1);
    assert!(out.contains("## Historical skills (inventory only)"));
    assert!(out.contains("`beta`"));
    assert!(!out.contains("SkillTool(\"beta\")"));
}

#[test]
fn skill_recovery_does_not_let_prose_suppress_a_reload_entry() {
    let out = super::ensure_skill_recovery(
        "Next, plan the implementation".to_owned(),
        &["plan".to_owned()],
        &[],
    );
    assert!(out.contains("## Recovery resources (hard guarantee)"));
    assert!(out.contains("SkillTool(\"plan\")"));
    let out = super::ensure_skill_recovery(
        "Recovery: reload multitask before delegating".to_owned(),
        &["multitask".to_owned()],
        &[],
    );
    assert!(!out.contains("## Recovery resources (hard guarantee)"));
}

#[test]
fn prior_summary_skill_lines_are_carried_forward() {
    use peri_acp_types::messages::BaseMessage;
    let prior = BaseMessage::human(format!(
        "{}\n\n## Recovery resources\n- SkillTool(\"alpha\")",
        peri_acp_types::compact::CONTINUATION_HINT
    ));
    let names = crate::agent::compact_v2::full::extract_skill_names_from_summaries(&[prior]);
    assert_eq!(names, vec!["alpha".to_owned()]);
}

#[test]
fn prose_backtick_does_not_suppress_active_recovery() {
    let out = super::ensure_skill_recovery(
        "we used `alpha` earlier for the plan".to_owned(),
        &["alpha".to_owned()],
        &[],
    );
    assert!(
        out.contains("## Recovery resources (hard guarantee)"),
        "{out}"
    );
    assert!(out.contains("SkillTool(\"alpha\")"), "{out}");

    let bullet = super::ensure_skill_recovery(
        "## Recovery resources\n- `alpha` — active in this session".to_owned(),
        &["alpha".to_owned()],
        &[],
    );
    assert!(
        !bullet.contains("## Recovery resources (hard guarantee)"),
        "{bullet}"
    );
}

#[test]
fn borrowed_transcript_entries_match_slice_skill_extraction() {
    use peri_acp_types::messages::BaseMessage;

    let prior = BaseMessage::human(format!(
        "{}\n\n## Recovery resources\n- SkillTool(\"alpha\")\n\n## Historical skills (inventory only)\n- `beta`",
        peri_acp_types::compact::CONTINUATION_HINT
    ));
    let mut transcript = crate::session::transcript::MessageTranscript::new();
    transcript.append(prior.clone());

    // Full Compact 只借 transcript 条目：引用迭代器必须与原切片路径逐项等价。
    let borrowed = transcript
        .entries()
        .iter()
        .filter_map(|entry| entry.as_message());
    assert_eq!(
        crate::agent::compact_v2::full::extract_skill_recovery_sections(borrowed),
        crate::agent::compact_v2::full::extract_skill_recovery_sections(std::slice::from_ref(
            &prior
        ))
    );
    assert_eq!(
        crate::agent::compact_v2::full::extract_skill_names(
            transcript
                .entries()
                .iter()
                .filter_map(|entry| entry.as_message())
        ),
        crate::agent::compact_v2::full::extract_skill_names(std::slice::from_ref(&prior))
    );
    assert_eq!(
        crate::agent::compact_v2::full::extract_skill_tool_names(
            transcript
                .entries()
                .iter()
                .filter_map(|entry| entry.as_message())
        ),
        crate::agent::compact_v2::full::extract_skill_tool_names(&[prior])
    );
}

#[test]
fn prior_active_recovery_survives_a_second_full() {
    use peri_acp_types::messages::BaseMessage;

    let first = super::ensure_skill_recovery(
        "summary one".to_owned(),
        &["alpha".to_owned()],
        &["beta".to_owned()],
    );
    let prior = BaseMessage::human(format!(
        "{}\n\n{first}",
        peri_acp_types::compact::CONTINUATION_HINT
    ));
    let sections = crate::agent::compact_v2::full::extract_skill_recovery_sections(&[prior]);
    assert_eq!(sections.active, vec!["alpha".to_owned()]);
    assert_eq!(sections.historical, vec!["beta".to_owned()]);

    // The second Full summary omits both; the prior active obligation must be
    // restored, while the historical entry stays inventory-only.
    let second = super::ensure_skill_recovery(
        "summary two".to_owned(),
        &sections.active,
        &sections.historical,
    );
    assert!(
        second.contains("## Recovery resources (hard guarantee)"),
        "{second}"
    );
    assert!(second.contains("SkillTool(\"alpha\")"), "{second}");
    assert!(
        second.contains("## Historical skills (inventory only)"),
        "{second}"
    );
    assert!(second.contains("`beta`"), "{second}");
    assert!(!second.contains("SkillTool(\"beta\")"), "{second}");
}

#[test]
fn active_skill_listed_under_historical_still_gets_reload() {
    let out = super::ensure_skill_recovery(
        "## Historical skills (inventory only)\n- `alpha`".to_owned(),
        &["alpha".to_owned()],
        &[],
    );
    assert!(
        out.contains("## Recovery resources (hard guarantee)"),
        "{out}"
    );
    assert!(out.contains("SkillTool(\"alpha\")"), "{out}");
}

#[test]
fn ordinary_task_bullets_are_not_active_skills() {
    use peri_acp_types::messages::BaseMessage;
    let prior = BaseMessage::human(format!(
        "{}\n\n## Next steps\n- alpha\n- beta",
        peri_acp_types::compact::CONTINUATION_HINT
    ));
    let sections = crate::agent::compact_v2::full::extract_skill_recovery_sections(&[prior]);
    assert!(sections.active.is_empty(), "{sections:?}");
    assert!(sections.historical.is_empty(), "{sections:?}");
}

#[test]
fn a_later_heading_ends_the_active_recovery_section() {
    let out = super::ensure_skill_recovery(
        "## Recovery resources\n- SkillTool(\"beta\")\n\n## Next steps\n- alpha".to_owned(),
        &["alpha".to_owned()],
        &[],
    );
    assert!(
        out.contains("## Recovery resources (hard guarantee)"),
        "{out}"
    );
    assert!(out.contains("SkillTool(\"alpha\")"), "{out}");
}

#[test]
fn a_negated_reload_in_the_historical_section_does_not_count() {
    let out = super::ensure_skill_recovery(
        "## Historical skills (inventory only)\nDo not reload alpha".to_owned(),
        &["alpha".to_owned()],
        &[],
    );
    assert!(
        out.contains("## Recovery resources (hard guarantee)"),
        "{out}"
    );
    assert!(out.contains("SkillTool(\"alpha\")"), "{out}");
}

#[test]
fn recovery_does_not_turn_operational_notes_into_reload_calls_over_forty_handoffs() {
    use peri_acp_types::compact::{extract_skill_recovery_sections, CONTINUATION_HINT};
    use peri_acp_types::messages::BaseMessage;

    let mut previous = BaseMessage::human(format!(
        "{CONTINUATION_HINT}\n## Recovery resources\n- SkillTool(\"alpha\")\n\
        - 任务文件 /tmp/task.md\n- 主日志 /tmp/run.log\n- Contract: operator only\n\
        ## Historical skills\n- `beta`"
    ));
    for round in 1..=40 {
        let prior = extract_skill_recovery_sections([&previous]);
        let draft = format!(
            "## Recovery resources\n- checkpoint-{round} belongs to the operator\n\
            - 下一次 check receipt\n- plan the next step\n- `README.md` is required\n\
            ## Next steps\n- update report"
        );
        let next = super::ensure_skill_recovery(draft, &prior.active, &prior.historical);
        assert_eq!(
            next.matches("SkillTool(").count(),
            1,
            "round {round}: {next}"
        );
        assert!(next.contains("SkillTool(\"alpha\")"));
        assert!(next.contains("## Historical skills (inventory only)\n"));
        assert!(next.contains("- `beta`"));
        previous = BaseMessage::human(format!("{CONTINUATION_HINT}\n{next}"));
    }
}

#[test]
fn an_unclosed_example_cannot_swallow_the_generated_inventory() {
    for fence in ["````", "~~~"] {
        let draft = format!(
            "Recovery: reload multitask before delegating\n{fence}md\n- SkillTool(\"example\")"
        );
        let active = vec!["multitask".to_owned(), "alpha".to_owned()];
        let historical = vec!["beta".to_owned()];
        let out = super::ensure_skill_recovery(draft, &active, &historical);
        let parsed = peri_acp_types::compact::parse_skill_recovery_sections(&out);
        assert_eq!(parsed.active, active);
        assert_eq!(parsed.historical, historical);
        assert_eq!(
            super::ensure_skill_recovery(out.clone(), &active, &historical),
            out
        );
    }
}

#[test]
fn grouped_calls_and_explicit_withdrawals_are_not_reissued() {
    let draft = "## 2. Recovery resources\n\
        - `SkillTool(\"a\")`；`SkillTool(\"b\")`、`SkillTool(\"c\")`.\n\
        - `temp` was invoked then explicitly retracted; not an active obligation.\n\
        - SkillTool(\"closed\") — explicitly ended; do not reload\n\
        - `retry` reload failed";
    let names = ["a", "b", "c", "temp", "closed", "retry"].map(str::to_owned);
    let out = super::ensure_skill_recovery(draft.to_owned(), &names, &[]);
    let added = out.strip_prefix(draft).unwrap();
    assert_eq!(added.matches("SkillTool(").count(), 1, "{out}");
    assert!(added.contains("SkillTool(\"retry\")"));
    assert_eq!(super::ensure_skill_recovery(out.clone(), &names, &[]), out);
}

#[test]
fn explicit_exit_supersedes_the_prior_activation_until_reactivated() {
    use peri_acp_types::compact::{extract_skill_recovery_sections, CONTINUATION_HINT};
    use peri_acp_types::messages::BaseMessage;
    let prior = BaseMessage::human(format!(
        "{CONTINUATION_HINT}\n## Recovery resources\n- SkillTool(\"alpha\")"
    ));
    for section in ["Historical skills", "Recovery resources"] {
        let draft = format!(
            "## Recovery resources\n- SkillTool(\"alpha\")\n\
            ## {section}\n- SkillTool(\"alpha\") — explicitly ended; do not reload"
        );
        let out = super::ensure_skill_recovery(draft.clone(), &["alpha".into()], &[]);
        assert_eq!(out, draft);
        let exit = BaseMessage::human(format!("{CONTINUATION_HINT}\n{out}"));
        let after = extract_skill_recovery_sections([&prior, &exit]);
        assert!(after.active.is_empty());
        assert_eq!(after.historical, ["alpha"]);
        let second = super::ensure_skill_recovery("done".into(), &after.active, &after.historical);
        assert!(!second.contains("SkillTool("));
        let again = BaseMessage::human(format!(
            "{CONTINUATION_HINT}\n## Recovery resources\n- SkillTool(\"alpha\")"
        ));
        let restored = extract_skill_recovery_sections([&prior, &exit, &again]);
        assert_eq!(restored.active, ["alpha"]);
        assert!(restored.historical.is_empty());
    }
}
