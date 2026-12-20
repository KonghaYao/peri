//! Exercise the real credentials MCP transport with DEBUG/TRACE enabled. No
//! production credentials or external network are used by this regression.
use crate::model_auth::server::Capability;
use crate::model_auth::METHOD;
use peri_model::RequestAuth;
use rmcp::model::{ClientRequest, CustomRequest};
use rmcp::service::PeerRequestOptions;
use rmcp::ServiceExt;
use std::fmt;
use std::sync::atomic::AtomicU64;

use tracing::field::Field;
use tracing::field::Visit;
use tracing::level_filters::LevelFilter;
use tracing::span::Attributes;
use tracing::span::Id;
use tracing::span::Record;
use tracing::Event;
use tracing::Metadata;
use tracing::Subscriber;

use crate::model_auth::client::tests::MockIssuer;
use crate::model_auth::client::tests::Mode;
use serde_json::json;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Capture {
    level: LevelFilter,
    text: Arc<Mutex<String>>,
    next_span: Arc<AtomicU64>,
}

struct Fields<'output>(&'output mut String);

impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        use fmt::Write;
        write!(self.0, " {}={value:?}", field.name()).unwrap();
    }
}

impl Subscriber for Capture {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= &self.level
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(self.level)
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(self.next_span.fetch_add(1, Ordering::Relaxed))
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        if self.enabled(event.metadata()) {
            let mut text = self.text.lock().unwrap();
            event.record(&mut Fields(&mut text));
            text.push('\n');
        }
    }
}

fn check_mcp_logs(level: LevelFilter) {
    let capture = Capture {
        level,
        text: Arc::new(Mutex::new(String::new())),
        next_span: Arc::new(AtomicU64::new(1)),
    };
    let _subscriber = tracing::subscriber::set_default(capture.clone());
    // All spawned MCP tasks run under this thread's subscriber, without a
    // process-global tracing installation that would affect other unit tests.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mock = MockIssuer::start().await;
            let dir = tempfile::tempdir().unwrap();
            let manager = mock.manager(dir.path(), "trace-fixture");
            crate::model_auth::client::tests::seed(&manager, 5000).await;
            let credential = manager.credential(CancellationToken::new()).await.unwrap();
            assert_eq!(credential.bearer(), "synthetic-access-initial");

            // Business Err is carried by a successful CustomResult. Its server
            // boundary must still preserve the actual OAuth code/description.
            *mock.state.mode.lock().unwrap() = Mode::InvalidGrant;
            let error = manager
                .refresh_after_unauthorized(&credential, CancellationToken::new())
                .await
                .unwrap_err();
            assert!(error.to_string().contains("invalid_grant"));
            assert!(error
                .to_string()
                .contains("synthetic OAuth provider diagnosis"));

            // A JSON-RPC Error follows a different rmcp branch; verify that
            // removing successful payload logging did not silence this path.
            let (client_io, server_io) = tokio::io::duplex(64 * 1024);
            let server = Capability(manager.server.clone());
            let server_task = tokio::spawn(async move {
                server
                    .serve(server_io)
                    .await
                    .unwrap()
                    .waiting()
                    .await
                    .unwrap();
            });
            let mut client = ().serve(client_io).await.unwrap();
            let handle = client
                .peer()
                .send_request_with_option(
                    ClientRequest::CustomRequest(CustomRequest::new(
                        METHOD,
                        Some(json!({"invalid_operation":true})),
                    )),
                    PeerRequestOptions::no_options(),
                )
                .await
                .unwrap();
            assert!(handle
                .await_response()
                .await
                .unwrap_err()
                .to_string()
                .contains("Invalid auth operation"));
            let _ = client.close_with_timeout(Duration::from_secs(1)).await;
            peri_time::timeout(Duration::from_secs(2), server_task)
                .await
                .unwrap()
                .unwrap();
        });

    let logs = capture.text.lock().unwrap();
    assert!(
        logs.contains("peri/chatgpt_auth"),
        "real MCP request was not logged"
    );
    assert!(
        logs.contains("response message"),
        "successful response metadata was not logged"
    );
    for token in [
        "synthetic-access-initial",
        "synthetic-refresh-initial",
        "synthetic-stored-id-token",
    ] {
        assert!(
            !logs.contains(token),
            "successful credential payload was logged at {level}"
        );
    }
    assert!(logs.contains("invalid_grant"));
    assert!(logs.contains("synthetic OAuth provider diagnosis"));
    assert_eq!(
        logs.matches("ChatGPT authentication operation failed")
            .count(),
        1
    );
    assert!(logs.contains("response error"));
    assert!(logs.contains("Invalid auth operation"));
    if level == LevelFilter::TRACE {
        assert!(
            logs.contains("response message payload"),
            "successful response payload marker was not logged at TRACE"
        );
        assert!(logs.contains("direction=\"incoming\""));
        assert!(logs.contains("direction=\"outgoing\""));
    }
}

#[test]
fn credentials_mcp_debug_omits_success_tokens_but_keeps_errors() {
    check_mcp_logs(LevelFilter::DEBUG);
}

#[test]
fn credentials_mcp_trace_omits_success_tokens_but_keeps_errors() {
    check_mcp_logs(LevelFilter::TRACE);
}

#[test]
fn detached_refresh_errors_and_worker_panics_are_visible_without_tokens() {
    let capture = Capture {
        level: LevelFilter::TRACE,
        text: Arc::new(Mutex::new(String::new())),
        next_span: Arc::new(AtomicU64::new(1)),
    };
    let _subscriber = tracing::subscriber::set_default(capture.clone());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mock = MockIssuer::start().await;
            let dir = tempfile::tempdir().unwrap();
            let manager = mock.manager(dir.path(), "detached-fixture");
            crate::model_auth::client::tests::seed(&manager, 0).await;
            *mock.state.mode.lock().unwrap() = Mode::Pending;
            let cancellation = CancellationToken::new();
            let work = manager.credential(cancellation.clone());
            let cancel = async {
                mock.state.pending_refresh.notified().await;
                cancellation.cancel();
            };
            let (result, ()) =
                tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(work, cancel) })
                    .await
                    .unwrap();
            assert!(result.unwrap_err().is_cancelled());
            *mock.state.mode.lock().unwrap() = Mode::MissingScope;
            mock.state.release_refresh.notify_one();
            let account = tokio::time::timeout(
                Duration::from_secs(5),
                crate::model_auth::client::tests::stored(&manager),
            )
            .await
            .unwrap();
            assert!(account.tokens.is_none() && account.binding.is_none());
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let logged = capture
                        .text
                        .lock()
                        .unwrap()
                        .contains("ChatGPT refresh transaction failed");
                    if logged {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();

            let other_mock = MockIssuer::start().await;
            let mut crashing = other_mock.manager(dir.path(), "panic-fixture");
            let calls = Arc::new(AtomicUsize::new(0));
            Arc::get_mut(&mut crashing.server).unwrap().clock = Arc::new(move || {
                assert_eq!(
                    calls.fetch_add(1, Ordering::SeqCst),
                    0,
                    "synthetic clock failure"
                );
                1000
            });
            crate::model_auth::client::tests::seed(&crashing, 0).await;
            let error = tokio::time::timeout(
                Duration::from_secs(5),
                crashing.credential(CancellationToken::new()),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert!(error.to_string().contains("unavailable"));
        });
    let logs = capture.text.lock().unwrap();
    assert!(logs.contains("ChatGPT refresh transaction failed"));
    assert!(logs.contains("missing_scope"));
    assert!(logs.contains("ChatGPT refresh task failed"));
    for token in [
        "synthetic-access-initial",
        "synthetic-refresh-initial",
        "synthetic-access-rotated",
        "synthetic-refresh-rotated",
        "synthetic-stored-id-token",
    ] {
        assert!(!logs.contains(token), "refresh diagnostics exposed a token");
    }
}
