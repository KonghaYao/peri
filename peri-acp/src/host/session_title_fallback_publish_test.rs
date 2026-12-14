//! Fallback commit and notification publication race regressions.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generation_waits_for_fallback_publication_before_checking_replaceability() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("POST", mockito::Matcher::Any)
        .with_header("content-type", "text/event-stream")
        .with_body_from_request(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            sse_reply(&json!({"title": TITLE}).to_string())
        })
        .create_async()
        .await;
    let url = server.url();
    let h = ActivationHarness::assemble(&url, server, mock).await;
    let slot = title_slot(&h).await;
    let hooks = slot.install_test_hooks();
    let fallback = "hello";
    observe_with_slot(&h, &slot, MessageContent::text(fallback));
    tokio::time::timeout(Duration::from_secs(5), hooks.fallback_committed.notified())
        .await
        .expect("fallback commit must pause before publishing notification");
    observe_with_slot(&h, &slot, MessageContent::text(QUESTION));
    tokio::time::timeout(Duration::from_secs(5), hooks.generate_started.notified())
        .await
        .expect("seeded generation must start");
    let checked_early = tokio::time::timeout(
        Duration::from_millis(100),
        hooks.generate_checked.notified(),
    )
    .await
    .is_ok();
    hooks.release_fallback.notify_one();
    assert!(
        !checked_early,
        "metadata readiness must wait for the fallback publication lock"
    );
    wait_for_stored_title(&h, TITLE).await;
    wait_for_worker_idle(&slot).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        stored_title_notifications(&h),
        vec![fallback.to_owned(), TITLE.to_owned()]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slot_cancel_after_fallback_commit_still_publishes_title() {
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("POST", mockito::Matcher::Any)
        .with_header("content-type", "text/event-stream")
        .with_body_from_request(move |_| sse_reply(&json!({"title": TITLE}).to_string()))
        .create_async()
        .await;
    let url = server.url();
    let h = ActivationHarness::assemble(&url, server, mock).await;
    let slot = title_slot(&h).await;
    let hooks = slot.install_test_hooks();
    let fallback = "hello";
    observe_with_slot(&h, &slot, MessageContent::text(fallback));
    tokio::time::timeout(Duration::from_secs(5), hooks.fallback_committed.notified())
        .await
        .expect("fallback commit must pause before publishing notification");
    slot.cancel();
    hooks.release_fallback.notify_one();
    wait_for_stored_title(&h, fallback).await;
    wait_for_worker_idle(&slot).await;
    assert_eq!(
        h.cfg
            .session_resources
            .load_session_meta(&h.session_id)
            .await
            .unwrap()
            .title
            .as_deref(),
        Some(fallback)
    );
    assert_eq!(stored_title_notifications(&h), vec![fallback.to_owned()]);
}
