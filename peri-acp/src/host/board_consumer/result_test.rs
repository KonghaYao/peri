use super::*;
use peri_acp_types::workflow::AgentRunResult;

#[tokio::test]
async fn board_submit_forwards_oversized_result_to_board_result() {
    let result = format!("implemented {}", "😀".repeat(500));
    assert!(result.encode_utf16().count() > 1000);
    let f = Fixture::with_submits(
        json!("done"),
        vec![json!({"status": "completed", "result": result.clone()})],
    );
    let outcome = run_claim(&f, "implementation", "claim-submit-long").await;
    assert!(outcome.is_ok(), "{outcome:?}");
    let prompt = f.model.params.lock()[0].prompt.clone();
    assert!(prompt.contains("stored in full without truncation"));
    assert!(prompt.contains("BoardStatus view=result"));
    assert!(!prompt.contains("1000 UTF-16"));
    assert!(!prompt.contains("shows a summary"));
    assert!(!prompt.contains("full result to a file"));
    let results = f.wire.arguments("BoardResult");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["status"], "completed");
    assert_eq!(results[0]["result"], result);
    let outputs = f.model.outputs.lock();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].is_error(), Some(false));
}

#[tokio::test]
async fn fallback_text_forwards_oversized_result_without_blocking() {
    let result = format!(" {}\r\n", "😀".repeat(499));
    assert_eq!(result.encode_utf16().count(), 1001);
    let f = Fixture::new(json!(result.clone()));
    let outcome = run_claim(&f, "implementation", "claim-text-long").await;
    assert!(outcome.is_ok(), "{outcome:?}");
    let results = f.wire.arguments("BoardResult");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["status"], "completed");
    assert_eq!(results[0]["result"], result);
}

#[tokio::test]
async fn oversized_review_pass_is_forwarded_for_board_persistence() {
    let result = format!("  PASS {}\n", "😀".repeat(500));
    assert!(result.encode_utf16().count() > 1000);
    let f = Fixture::new(json!({"status":"completed","result": result.clone()}));
    let outcome = run_claim(&f, "review", "claim-review-long").await;
    assert!(outcome.is_ok(), "{outcome:?}");
    let results = f.wire.arguments("BoardResult");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["status"], "completed");
    assert_eq!(results[0]["result"], result);
}

#[tokio::test]
async fn fallback_text_at_utf16_limit_stays_unchanged() {
    let result = format!("{}ab", "😀".repeat(499));
    assert_eq!(result.encode_utf16().count(), 1000);
    let f = Fixture::new(json!(result.clone()));
    let outcome = run_claim(&f, "implementation", "claim-text-limit").await;
    assert!(outcome.is_ok(), "{outcome:?}");
    let results = f.wire.arguments("BoardResult");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["status"], "completed");
    assert_eq!(results[0]["result"], result);
}

#[tokio::test]
async fn board_submit_forwards_result_over_64kib_intact() {
    let result = format!("implemented\n{}", "界😀e\u{301}\r\n".repeat(6_000));
    assert!(result.len() > 64 * 1024);
    let f = Fixture::with_submits(
        json!("done"),
        vec![json!({"status": "completed", "result": result.clone()})],
    );
    let outcome = run_claim(&f, "implementation", "claim-submit-64k").await;
    assert!(outcome.is_ok(), "{outcome:?}");
    let results = f.wire.arguments("BoardResult");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["status"], "completed");
    assert_eq!(results[0]["result"], result);
    let outputs = f.model.outputs.lock();
    assert_eq!(outputs[0].is_error(), Some(false));
}

#[tokio::test]
async fn fallback_text_forwards_result_over_64kib_without_blocking() {
    let result = format!("report\n{}", "界😀e\u{301}\r\n".repeat(6_000));
    assert!(result.len() > 64 * 1024);
    let f = Fixture::new(json!(result.clone()));
    let outcome = run_claim(&f, "implementation", "claim-text-64k").await;
    assert!(outcome.is_ok(), "{outcome:?}");
    let results = f.wire.arguments("BoardResult");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["status"], "completed");
    assert_eq!(results[0]["result"], result);
}

fn dead_outcome(reason: Option<&str>, detail: Option<String>) -> AgentRunResult {
    AgentRunResult::Dead {
        scope_close_incomplete: false,
        reason: reason.map(str::to_owned),
        detail,
        duration_ms: None,
        token_count: None,
    }
}

#[tokio::test]
async fn max_iterations_failure_evidence_includes_detail_and_workspace_hint() {
    let f = Fixture::new(json!("ignored"));
    *f.model.outcome.lock() = Some(dead_outcome(
        Some("max-iterations"),
        Some("Max iterations exceeded (200)".into()),
    ));
    let result = run_claim(&f, "implementation", "claim-max-iterations").await;
    assert!(result.is_ok(), "{result:?}");
    let results = f.wire.arguments("BoardResult");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["status"], "failed");
    let evidence = results[0]["result"].as_str().expect("failed evidence");
    assert!(evidence.contains("max-iterations"), "{evidence}");
    assert!(
        evidence.contains("Max iterations exceeded (200)"),
        "{evidence}"
    );
    assert!(
        evidence.contains("uncommitted changes") && evidence.contains("existing commits"),
        "{evidence}"
    );
    assert!(evidence.contains("before retrying"), "{evidence}");
    assert_eq!(
        evidence,
        format!(
            "max-iterations: Max iterations exceeded (200)\n{}",
            "Coordinator: check the workspace for uncommitted changes or existing commits before retrying."
        )
    );
    assert!(results[0].get("followUps").is_none());
}

#[tokio::test]
async fn oversized_dead_failure_evidence_keeps_full_detail_and_the_retry_hint() {
    let hint = "Coordinator: check the workspace for uncommitted changes or existing commits before retrying.";
    for (detail, over_64kib) in [
        (
            format!("Max iterations exceeded (200): {}", "😀".repeat(800)),
            false,
        ),
        (
            format!("Max iterations exceeded (200): {}", "😀".repeat(20_000)),
            true,
        ),
    ] {
        assert_eq!(detail.len() > 64 * 1024, over_64kib);
        let f = Fixture::new(json!("ignored"));
        *f.model.outcome.lock() = Some(dead_outcome(Some("max-iterations"), Some(detail.clone())));
        let result = run_claim(&f, "implementation", "claim-max-iterations-long").await;
        assert!(result.is_ok(), "{result:?}");
        let results = f.wire.arguments("BoardResult");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["status"], "failed");
        let evidence = results[0]["result"].as_str().expect("failed evidence");
        assert_eq!(evidence, format!("max-iterations: {detail}\n{hint}"));
        assert!(evidence.encode_utf16().count() > 1000);
        assert!(!evidence.contains("[truncated"));
    }
}

#[tokio::test]
async fn dead_failure_evidence_replaces_nul_bytes() {
    for (detail, expected) in [
        ("short\0detail".to_string(), "short\u{fffd}detail"),
        (
            format!("{}nul\0detail", "a".repeat(1200)),
            "nul\u{fffd}detail",
        ),
    ] {
        let f = Fixture::new(json!("ignored"));
        *f.model.outcome.lock() = Some(dead_outcome(Some("max\0iterations"), Some(detail)));
        let result = run_claim(&f, "implementation", "claim-dead-nul").await;
        assert!(result.is_ok(), "{result:?}");
        let results = f.wire.arguments("BoardResult");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["status"], "failed");
        let evidence = results[0]["result"].as_str().expect("failed evidence");
        assert!(!evidence.contains('\0'), "{evidence}");
        assert!(evidence.contains("max\u{fffd}iterations"), "{evidence}");
        assert!(evidence.contains(expected), "{evidence}");
        assert!(evidence.ends_with("before retrying."), "{evidence}");
    }
}
