//! Fallback commit and notification publication race regressions.

use super::*;
use crate::transport::types::AcpError;
use crate::transport::AcpTransport;
use async_trait::async_trait;
use serde_json::Value;
use std::sync::atomic::AtomicBool;

struct FlakyTransport {
    fail_next: AtomicBool,
    attempts: AtomicUsize,
    titles: std::sync::Mutex<Vec<String>>,
}

impl FlakyTransport {
    fn failing_once() -> Self {
        Self {
            fail_next: AtomicBool::new(true),
            attempts: AtomicUsize::new(0),
            titles: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }

    fn titles(&self) -> Vec<String> {
        self.titles.lock().unwrap().clone()
    }
}

#[async_trait]
impl AcpTransport for FlakyTransport {
    async fn send_request(&self, _method: &str, _params: Value) -> Result<Value, AcpError> {
        Ok(json!({}))
    }

    async fn send_notification(&self, _method: &str, params: Value) -> Result<(), AcpError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err(AcpError::new(-32603, "forced notification failure"));
        }
        if let Some(title) = params["update"]["title"].as_str() {
            self.titles.lock().unwrap().push(title.to_owned());
        }
        Ok(())
    }

    async fn recv(&self) -> Option<crate::transport::types::IncomingMessage> {
        None
    }

    async fn send_response(
        &self,
        _id: crate::transport::types::RequestId,
        _result: Result<Value, AcpError>,
    ) -> Result<(), AcpError> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_fallback_notification_is_retried_after_a_later_attempt() {
    let mut server = mockito::Server::new_async().await;
    let mock = server
        .mock("POST", mockito::Matcher::Any)
        .with_status(400)
        .with_body("bad request")
        .create_async()
        .await;
    let url = server.url();
    let h = ActivationHarness::assemble(&url, server, mock).await;
    let slot = title_slot(&h).await;
    let flaky = Arc::new(FlakyTransport::failing_once());
    let transport: Arc<dyn AcpTransport> = flaky.clone();
    {
        let naming = crate::host::session_title::SessionTitle::new(
            Arc::clone(&slot),
            &h.session_id,
            &h.cfg,
            &transport,
            true,
        );
        naming.observe(&MessageContent::text("hello"));
    }
    wait_for_stored_title(&h, "hello").await;
    wait_for_worker_idle(&slot).await;
    assert_eq!(flaky.attempts(), 1);
    assert!(flaky.titles().is_empty());
    {
        let naming = crate::host::session_title::SessionTitle::new(
            Arc::clone(&slot),
            &h.session_id,
            &h.cfg,
            &transport,
            true,
        );
        naming.observe(&MessageContent::text(QUESTION));
    }
    wait_for_worker_idle(&slot).await;
    assert_eq!(flaky.attempts(), 2);
    assert_eq!(flaky.titles(), vec!["hello".to_owned()]);
    assert_eq!(
        h.cfg
            .session_resources
            .load_session_meta(&h.session_id)
            .await
            .unwrap()
            .title
            .as_deref(),
        Some("hello")
    );
}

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
async fn shutdown_during_fallback_write_keeps_close_settlement_clean() {
    use std::sync::atomic::Ordering;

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
    hooks.pause_fallback_write.store(true, Ordering::Release);
    let fallback = "hello";
    observe_with_slot(&h, &slot, MessageContent::text(fallback));
    tokio::time::timeout(
        Duration::from_secs(5),
        hooks.fallback_write_entered.notified(),
    )
    .await
    .expect("fallback write must start");

    // Shutdown cancels the session's task token; an in-flight storage mutation
    // must finish rather than be dropped and poison pending writes.
    h.cfg
        .host_task_owner
        .as_ref()
        .expect("host task owner")
        .begin_shutdown();
    hooks.fallback_write_release.notify_one();
    hooks.release_fallback.notify_one();

    wait_for_stored_title(&h, fallback).await;
    wait_for_worker_idle(&slot).await;
    h.cfg
        .session_resources
        .mark_session_closing(&h.session_id)
        .await
        .expect("shutdown-cancelled fallback must not poison pending writes");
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
