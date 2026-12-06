//! Turn span identity contract: the public Swarm id and the Peri root session
//! id are separate attributes and are never substituted for each other.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

use super::{turn_span, ItemLog};
use crate::domain::{EnvironmentRef, SessionAgentAttributes, SessionState, StreamEvent};
use crate::store::{MemorySwarmStore, SwarmSessionRow, SwarmStore};

const LOGICAL_ID: &str = "agent-1";
const ROOT_SESSION_ID: &str = "0192f0c5-0000-7000-8000-000000000001";

fn session_row() -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: LOGICAL_ID.to_owned(),
        root_session_id: ROOT_SESSION_ID.to_owned(),
        actor_key: "agent/agent-1".to_owned(),
        cwd: "/tmp".to_owned(),
        state: SessionState::Idle,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: SessionAgentAttributes::default(),
        environment: EnvironmentRef::none(),
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq: 0,
    }
}

/// Captures only the gateway turn span's fields. `root_session_id` is declared
/// `Empty` and recorded after creation, so `record` must merge into the same
/// span entry.
#[derive(Clone)]
struct TurnSpanCapture {
    spans: Arc<Mutex<HashMap<u64, HashMap<String, String>>>>,
    next: Arc<AtomicU64>,
}

impl Default for TurnSpanCapture {
    fn default() -> Self {
        Self {
            spans: Arc::new(Mutex::new(HashMap::new())),
            // `tracing` rejects span id 0.
            next: Arc::new(AtomicU64::new(1)),
        }
    }
}

impl TurnSpanCapture {
    fn only_span(&self) -> HashMap<String, String> {
        let spans = self.spans.lock().expect("span capture lock");
        assert_eq!(spans.len(), 1, "expected one turn span, got {spans:?}");
        spans.values().next().cloned().expect("turn span")
    }
}

struct Fields<'a>(&'a mut HashMap<String, String>);

impl tracing::field::Visit for Fields<'_> {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

impl tracing::Subscriber for TurnSpanCapture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        if attributes.metadata().target() == crate::telemetry::TURN_SPAN_TARGET {
            let mut fields = HashMap::new();
            attributes.record(&mut Fields(&mut fields));
            self.spans
                .lock()
                .expect("span capture lock")
                .insert(id, fields);
        }
        tracing::span::Id::from_u64(id)
    }

    fn record(&self, id: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        let mut spans = self.spans.lock().expect("span capture lock");
        if let Some(fields) = spans.get_mut(&id.into_u64()) {
            values.record(&mut Fields(fields));
        }
    }

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, _: &tracing::Event<'_>) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[test]
fn turn_span_keeps_the_public_and_root_session_ids_distinct() {
    let capture = TurnSpanCapture::default();
    let _subscriber = tracing::subscriber::set_default(capture.clone());
    tracing::callsite::rebuild_interest_cache();

    drop(turn_span(
        LOGICAL_ID,
        Some(ROOT_SESSION_ID),
        "req-1",
        "turn_1",
    ));

    let fields = capture.only_span();
    assert_eq!(
        fields.get("session_id").map(String::as_str),
        Some(LOGICAL_ID),
        "session_id stays the public logical id: {fields:?}"
    );
    assert_eq!(
        fields.get("root_session_id").map(String::as_str),
        Some(ROOT_SESSION_ID),
        "root_session_id carries the Peri session identity: {fields:?}"
    );
    assert_eq!(fields.get("request_id").map(String::as_str), Some("req-1"));
    assert_eq!(fields.get("turn_id").map(String::as_str), Some("turn_1"));
}

#[test]
fn turn_span_omits_the_root_id_instead_of_substituting_the_logical_id() {
    let capture = TurnSpanCapture::default();
    let _subscriber = tracing::subscriber::set_default(capture.clone());
    tracing::callsite::rebuild_interest_cache();

    drop(turn_span(LOGICAL_ID, None, "req-1", "turn_1"));

    let fields = capture.only_span();
    assert_eq!(
        fields.get("session_id").map(String::as_str),
        Some(LOGICAL_ID)
    );
    assert!(
        !fields.contains_key("root_session_id"),
        "an unknown root id must not fall back to the logical id: {fields:?}"
    );
}

#[tokio::test]
async fn begin_turn_reads_the_persisted_root_session_id_for_the_span() {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    store
        .swarm_upsert_session(session_row())
        .await
        .expect("session row");
    let (channel, _events) = broadcast::channel::<StreamEvent>(8);
    let log = ItemLog::new(LOGICAL_ID, store, channel, Arc::new(AtomicU64::new(0)));

    let capture = TurnSpanCapture::default();
    let _subscriber = tracing::subscriber::set_default(capture.clone());
    tracing::callsite::rebuild_interest_cache();

    log.begin_turn("req-1", "turn_1").await.expect("begin turn");

    let fields = capture.only_span();
    assert_eq!(
        fields.get("session_id").map(String::as_str),
        Some(LOGICAL_ID)
    );
    assert_eq!(
        fields.get("root_session_id").map(String::as_str),
        Some(ROOT_SESSION_ID),
        "the turn span must read the persisted root id: {fields:?}"
    );
    assert_eq!(fields.get("turn_id").map(String::as_str), Some("turn_1"));
}
