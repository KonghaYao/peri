//! ACP v2 transport-backed event routing for TUI and stdio.

mod agent_event;

use agent_client_protocol_schema::v2::SessionUpdate;
use async_trait::async_trait;
use dashmap::DashMap;
use peri_acp_types::event::{CompactStrategy, ExecutorEvent};
use peri_acp_types::PeriCaps;
use serde_json::json;
use std::sync::Arc;
use tracing::error;

use crate::event;
use crate::event::activity;
use crate::transport::AcpTransport;

/// EventSink 契约（L5：事实源 peri-acp-types::event）。
pub use peri_acp_types::event::EventSink;
use peri_acp_types::event::EventSinkError;

pub(super) use transport_event_sink::attach_child_origin;

pub use transport_event_sink::CompactCommitObserver;

pub use transport_event_sink::TransportEventSink;

/// Shared terminal projection for local consumers, stdio and late settlement failures.
pub(crate) fn idle_update(reason: &str) -> serde_json::Value {
    let mut update = json!({"sessionUpdate":"state_update","state":"idle","stopReason":reason});
    if reason == "error" {
        update["error"] = json!({"code":-32603, "message":"Peri execution failed"});
    }
    update
}

#[derive(Clone, Copy)]
pub(crate) enum RunKind {
    Execution,
    Queued,
    Continuation,
}

impl RunKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Execution => "execution",
            Self::Queued => "queued",
            Self::Continuation => "continuation",
        }
    }
}

pub(crate) const PENDING_CONTINUATION_KEY: &str = "peri.pendingContinuation";

pub(crate) fn set_pending_continuation(payload: &mut serde_json::Value, expected: bool) {
    payload["_meta"][PENDING_CONTINUATION_KEY] = json!(expected);
}

/// Attempt completion barrier. The event pump finishes before transcript
/// adoption and mailbox settlement. Publishing idle at that point allows an
/// immediate resume to race the previous turn's lifecycle lock.
#[derive(Clone, Default)]
pub(crate) struct AttemptCompletion(Arc<parking_lot::Mutex<Option<(serde_json::Value, bool)>>>);

impl AttemptCompletion {
    pub(crate) async fn publish(
        self,
        transport: &dyn AcpTransport,
        failed: bool,
        pending_continuation: bool,
    ) {
        let pending = self.0.lock().take();
        if let Some((mut payload, schema_two)) = pending {
            if schema_two {
                set_pending_continuation(&mut payload, pending_continuation);
            }
            if failed && payload["update"]["stopReason"] != "cancelled" {
                payload["update"] = idle_update("error");
            }
            if let Err(error) = transport.send_notification("session/update", payload).await {
                tracing::error!(%error, "failed to publish settled turn");
            }
        }
    }
}

#[cfg(test)]
#[path = "event_sink_test.rs"]
mod tests;

#[cfg(test)]
#[path = "event_sink/compact_observer_test.rs"]
mod compact_observer_tests;

#[path = "event_sink/transport_event_sink.rs"]
mod transport_event_sink;
