//! Summary view ordering, filtering and bounds for the collapsed TUI panel.
use super::{outcome, Board};
use peri_acp_types::board::SUMMARY_TASK_LIMIT;
use serde_json::{json, Value};

#[tokio::test]
async fn summary_lists_bounded_active_exceptions_in_state_order() {
    let b = Board::new().await;
    let rows = b
        .create(json!([
            {"key":"fail1","text":"fail one"},
            {"key":"fail2","text":"fail two"},
            {"key":"fail3","text":"fail three"},
            {"key":"block1","text":"block one"},
            {"key":"block2","text":"block two"},
            {"key":"claim1","text":"claim one"},
            {"key":"claim2","text":"claim two"},
            {"key":"ready","text":"ready one"},
            {"key":"done","text":"done one"},
            {"key":"wait","text":"wait one","needs":[{"key":"done"}]},
            {"key":"cancel","text":"cancel one"}
        ]))
        .await;
    let id = |text: &str| -> String {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["text"] == text)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let task = |text: &str| -> Value { json!({"id": id(text)}) };
    for text in ["fail one", "fail two", "fail three"] {
        let ticket = b.claim(&task(text)).await;
        let mut failed = outcome(&ticket, "boom");
        failed["status"] = json!("failed");
        assert_eq!(b.ok("BoardResult", failed).await["state"], "failed");
    }
    for text in ["block one", "block two"] {
        b.ok(
            "BoardControl",
            json!({"action":"block","taskId":id(text),"reason":"hold"}),
        )
        .await;
    }
    for text in ["claim one", "claim two"] {
        b.claim(&task(text)).await;
    }
    let done = b.claim(&task("done one")).await;
    b.complete(&done, "ok").await;
    b.ok(
        "BoardControl",
        json!({"action":"cancel","taskId":id("cancel one"),"reason":"skip"}),
    )
    .await;

    let summary = b.ok("BoardStatus", json!({})).await;
    assert_eq!(summary["counts"]["total"], 11);
    for (state, n) in [
        ("failed", 3),
        ("blocked", 2),
        ("claimed", 2),
        ("ready", 2),
        ("waiting", 0),
        ("completed", 1),
        ("canceled", 1),
    ] {
        assert_eq!(summary["counts"][state], n, "{state}");
    }
    let tasks = summary["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), SUMMARY_TASK_LIMIT);
    let states: Vec<_> = tasks
        .iter()
        .map(|task| task["state"].as_str().unwrap())
        .collect();
    assert_eq!(
        states,
        ["failed", "failed", "failed", "blocked", "blocked", "claimed"]
    );
    let ids: Vec<_> = tasks
        .iter()
        .map(|task| task["id"].as_str().unwrap())
        .collect();
    let fail_ids = [id("fail one"), id("fail two"), id("fail three")];
    let fail_refs: Vec<&str> = fail_ids.iter().map(String::as_str).collect();
    assert_eq!(&ids[..3], fail_refs.as_slice());
    let block_ids = [id("block one"), id("block two")];
    let block_refs: Vec<&str> = block_ids.iter().map(String::as_str).collect();
    assert_eq!(&ids[3..5], block_refs.as_slice());
    let claim_one = id("claim one");
    assert_eq!(ids[5], claim_one.as_str());
    for hidden in [
        "claim two",
        "ready one",
        "wait one",
        "done one",
        "cancel one",
    ] {
        let hidden = id(hidden);
        assert!(
            !ids.contains(&hidden.as_str()),
            "{hidden} must not be a summary row"
        );
    }

    let bounded = b
        .ok(
            "BoardStatus",
            json!({"view":"summary","limit":200,"sort":"id"}),
        )
        .await;
    assert_eq!(
        bounded["tasks"].as_array().unwrap().len(),
        SUMMARY_TASK_LIMIT
    );
    let bounded_states: Vec<_> = bounded["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["state"].as_str().unwrap())
        .collect();
    assert_eq!(bounded_states, states);
    let full = b
        .ok(
            "BoardStatus",
            json!({"view":"tasks","sort":"state","limit":32}),
        )
        .await;
    let expected: Vec<_> = full["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|task| {
            matches!(
                task["state"].as_str(),
                Some("failed" | "blocked" | "claimed")
            )
        })
        .take(SUMMARY_TASK_LIMIT)
        .map(|task| task["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, expected);
}
