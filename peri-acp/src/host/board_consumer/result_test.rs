use super::*;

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
    assert!(prompt.contains("stores the full text for the owning Coordinator"));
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
