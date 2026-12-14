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

/// Per-turn completion barrier. The event pump finishes before transcript
/// adoption and mailbox settlement. Publishing idle at that point allows an
/// immediate resume to race the previous turn's lifecycle lock.
#[derive(Clone, Default)]
pub(crate) struct TurnCompletion(Arc<parking_lot::Mutex<Option<serde_json::Value>>>);

impl TurnCompletion {
    pub(crate) async fn publish(self, transport: &dyn AcpTransport, failed: bool) {
        let pending = self.0.lock().take();
        if let Some(mut payload) = pending {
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
