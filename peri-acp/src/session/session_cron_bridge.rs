//! Session-scoped cron bridge: MCP trigger resource → Host continuation scheduler.
//!
//! Lives exactly as long as its owning [`crate::session::AcpSession`]: created
//! at the session publication boundary, dropped (task aborted) when the
//! session closes. Survives turn end and session/cancel.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use peri_acp_types::cron::CronContinuationRequest;
use peri_acp_types::ports::McpPoolPort;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub struct SessionCronBridge {
    handle: tokio::task::JoinHandle<()>,
    shutdown: CancellationToken,
    activity: Arc<()>,
    dispatched: Arc<AtomicU64>,
}

impl SessionCronBridge {
    /// Read the MCP owner's outbox and forward complete triggers to
    /// Host's unified continuation scheduler. The bridge never writes the inbox:
    /// approval must happen before a trigger becomes model input.
    pub fn start(
        session_id: String,
        inbox: peri_acp_types::session::MessageQueue,
        pool: Arc<dyn McpPoolPort>,
        continuation_tx: mpsc::UnboundedSender<CronContinuationRequest>,
    ) -> Self {
        let shutdown = CancellationToken::new();
        let shutdown_clone = shutdown.clone();
        let activity = Arc::new(());
        let owner = Arc::downgrade(&activity);
        let dispatched = Arc::new(AtomicU64::new(0));
        let sequence = Arc::clone(&dispatched);
        let handle = peri_agent::session::cron_events::forward_cron_triggers(
            pool,
            shutdown_clone,
            move |trigger| {
                // Take ownership before the MCP outbox can be acknowledged.
                let Some(activity) = owner.upgrade() else {
                    return false;
                };
                sequence.fetch_add(1, Ordering::Release);
                continuation_tx
                    .send(CronContinuationRequest {
                        activity,
                        session_id: session_id.clone(),
                        inbox: inbox.clone(),
                        trigger,
                    })
                    .is_ok()
            },
        );
        Self {
            handle,
            shutdown,
            activity,
            dispatched,
        }
    }

    /// A change across two resource reads catches a firing that was queued
    /// and finished while the host was checking whether it could retire.
    pub(crate) fn idle_epoch(&self) -> Option<u64> {
        let epoch = self.dispatched.load(Ordering::Acquire);
        (Arc::strong_count(&self.activity) == 1).then_some(epoch)
    }

    /// Graceful stop: cancel token then abort as a backstop.
    pub fn shutdown(&mut self) {
        self.shutdown.cancel();
        self.handle.abort();
    }
}

impl Drop for SessionCronBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}
