//! The session owns an execution loop. rs-board owns queue selection and durable claims.
//! Delivery uses event cursors plus a bounded repair read for locally published tasks.

mod continuity;
mod dependencies;
mod execution;
mod visibility;
pub(super) use visibility::{history, worker_view};
mod ownership;
mod protocol;
mod worker_tools;

use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::ports::McpPoolPort;
use peri_acp_types::session::InboxHandle;
use peri_acp_types::workflow::AgentExecutor;
use peri_agent::session::async_router::AsyncRouter;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use self::execution::Execution;
use self::protocol::{Client, CHANNEL};
use super::interaction_router::SessionInteractionRouter;
use super::task_consumer::jobs::{Departure, Scheduler};
use super::task_consumer::runner::{self, Backend, ReconnectPolicy};

// Local per-session backpressure. rs-board owns shared queue eligibility,
// dependencies and leases; same-resource tasks serialize on the host lock.
const MAX_RUNNING: usize = 16;

pub(crate) struct BoardTaskConsumer {
    stop: CancellationToken,
    finished: CancellationToken,
    pool: Arc<dyn McpPoolPort>,
    connected: Arc<AtomicBool>,
}

struct Driver {
    work: Execution,
    mode: Arc<CoordinatorMode>,
    router: AsyncRouter,
    ui: Weak<SessionInteractionRouter>,
    session: String,
    connected: Arc<AtomicBool>,
    scheduler: Scheduler<String, u64>,
    dir: PathBuf,
    owner: Option<File>,
    cursor: String,
    repair_after: Option<String>,
    reconnect: bool,
}

impl BoardTaskConsumer {
    pub(crate) async fn start(
        pool: Arc<dyn McpPoolPort>,
        dir: PathBuf,
        executor: Arc<dyn AgentExecutor>,
        inbox: InboxHandle,
        mode: Arc<CoordinatorMode>,
        session: String,
        ui: Weak<SessionInteractionRouter>,
    ) -> Result<Self, String> {
        let client = Client(pool.clone());
        // Start at the current cursor, then claim from the native queue. Never
        // replay historical conversations into a freshly opened coordinator.
        let cursor = client.cursor().await?;
        let owner = ownership::acquire(&dir, &session).await?;
        let stop = CancellationToken::new();
        let finished = CancellationToken::new();
        let connected = Arc::new(AtomicBool::new(owner.is_some()));
        let mut driver = Driver {
            work: Execution {
                client,
                executor,
                shutdown: stop.clone(),
                dir: dir.clone(),
                parent: session.clone(),
                progress: Arc::new(tokio::sync::Notify::new()),
            },
            router: AsyncRouter::new(inbox),
            mode,
            ui,
            session,
            connected: connected.clone(),
            scheduler: Scheduler::new(stop.clone(), Some(MAX_RUNNING)),
            dir,
            owner,
            cursor,
            repair_after: None,
            reconnect: false,
        };
        let signal = finished.clone().drop_guard();
        let cancel = stop.clone();
        tokio::spawn(async move {
            let _signal = signal;
            runner::run(&mut driver, &cancel).await;
            // Release ownership only after execution and settlement have drained.
            drop(driver);
        });
        Ok(Self {
            stop,
            finished,
            pool,
            connected,
        })
    }

    pub(super) fn ready(&self) -> bool {
        !self.stop.is_cancelled()
            && !self.finished.is_cancelled()
            && self.connected.load(Ordering::Acquire)
            && self.pool.has_instance("board")
    }

    pub(crate) fn stop(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        self.stop.cancel();
        self.finished.clone().cancelled_owned()
    }
}

/// Test-only handle for the isolated Board logger integration target.
///
/// The production consumer and its `Driver` stay private. This wrapper only
/// forwards the existing start/stop entry points so the independent test
/// binary can capture a process-global subscriber without changing the
/// consumer API, and it is compiled out when `test-support` is off.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub struct BoardConsumerTestHandle(BoardTaskConsumer);

#[cfg(feature = "test-support")]
impl BoardConsumerTestHandle {
    #[doc(hidden)]
    pub async fn start(
        pool: Arc<dyn McpPoolPort>,
        dir: PathBuf,
        executor: Arc<dyn AgentExecutor>,
        inbox: InboxHandle,
        mode: Arc<CoordinatorMode>,
        session: String,
    ) -> Result<Self, String> {
        BoardTaskConsumer::start(pool, dir, executor, inbox, mode, session, Weak::new())
            .await
            .map(Self)
    }

    #[doc(hidden)]
    pub async fn stop(&self) {
        self.0.stop().await;
    }
}

impl Drop for BoardTaskConsumer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Driver {
    fn log_departure(departure: &Departure<String>) {
        match &departure.outcome {
            Ok(Ok(())) => {}
            Ok(Err(error)) => warn!(%error, "Board execution not acknowledged"),
            Err(error) => warn!(%error, "Board task terminated unexpectedly"),
        }
    }

    async fn reconcile(&mut self) -> Result<(), String> {
        if self.owner.is_none() {
            self.owner = ownership::acquire(&self.dir, &self.session).await?;
            if self.owner.is_none() {
                return Ok(());
            }
            self.connected.store(true, Ordering::Release);
        }
        // A completion can race the after-tool hook that records a new task.
        // Recheck a bounded number of local IDs even when the event page was empty.
        for id in self.mode.board_task_page(self.repair_after.as_deref(), 4) {
            self.notify_terminal(&id).await?;
            self.repair_after = Some(id);
        }
        while self.scheduler.can_spawn() && !self.work.shutdown.is_cancelled() {
            let Some(held) = self.work.client.claim().await? else {
                break;
            };
            let work = self.work.clone();
            let id = held.id.clone();
            let epoch = held.epoch;
            let proof = held.proof.clone();
            let spawned = self
                .scheduler
                .spawn(id.clone(), epoch, move |cancel| async move {
                    work.run(held, cancel).await
                });
            if !spawned {
                // Never leave a claimed lease without a worker when the local
                // scheduler rejects an unexpected duplicate or full capacity.
                warn!(task_id = %id, "Board task was not scheduled");
                if let Err(error) = self
                    .work
                    .client
                    .call("task_release", json!({"proof":proof}))
                    .await
                {
                    warn!(%error, task_id = %id, "Board task release failed");
                }
                break;
            }
        }
        Ok(())
    }

    // Event snapshots can be older than a subsequent reopen. Read the current
    // root, and correlate the delivery with its native version.
    async fn notify_terminal(&self, id: &str) -> Result<(), String> {
        let Some(tracked_version) = self.mode.board_task_version(id) else {
            debug!(
                task_id = %id,
                skip_reason = "untracked",
                "Board terminal notification skipped"
            );
            return Ok(());
        };
        let value = match self
            .work
            .client
            .call("read", json!({"id":id,"limit":1}))
            .await
        {
            Ok(value) => value,
            Err(error) if error.contains("message_not_found") => {
                let delivery = format!("work:{id}:missing");
                if let Err(error) = self
                    .router
                    .route_board_delivery(
                        &delivery,
                        &format!("Board task #{id} is no longer available."),
                    )
                    .await
                {
                    warn!(
                        task_id = %id,
                        tracked_version,
                        root_state = "missing",
                        delivery_id = %delivery,
                        %error,
                        "Board terminal notification delivery failed"
                    );
                    return Err(error);
                }
                self.mode.forget_board_task(id, tracked_version);
                info!(
                    task_id = %id,
                    tracked_version,
                    root_state = "missing",
                    delivery_id = %delivery,
                    tracking_cleared = !self.mode.has_board_task(id),
                    "Board terminal notification delivered"
                );
                return Ok(());
            }
            Err(error) => {
                warn!(
                    task_id = %id,
                    tracked_version,
                    %error,
                    "Board terminal notification read failed"
                );
                return Err(error);
            }
        };
        let root = &value["message"];
        if root["id"].as_str() != Some(id) {
            warn!(
                task_id = %id,
                tracked_version,
                root_id = ?root["id"],
                "Board terminal notification rejected mismatched thread"
            );
            return Err("mismatched Board thread".into());
        }
        let task = &root["task"];
        let root_state = task["state"].as_str();
        let root_version = root["version"].as_u64();
        let Some(state @ ("completed" | "blocked" | "failed" | "canceled")) = root_state else {
            debug!(
                task_id = %id,
                tracked_version,
                root_state = root_state.unwrap_or("missing"),
                root_version,
                skip_reason = if root_state.is_some() {
                    "non_terminal"
                } else {
                    "unmatched_state"
                },
                "Board terminal notification skipped"
            );
            return Ok(());
        };
        let epoch = task["epoch"].as_u64().ok_or("missing task epoch")?;
        let text = task["result"]
            .as_str()
            .or_else(|| task["reason"].as_str())
            .or_else(|| task["blocked"]["reason"].as_str())
            .unwrap_or("Inspect the Board thread.");
        let version = root_version.ok_or("missing task version")?;
        match self.mode.board_task_version(id) {
            Some(latest) if latest > version => {
                debug!(
                    task_id = %id,
                    tracked_version,
                    latest_version = latest,
                    root_state = state,
                    root_version = version,
                    skip_reason = "stale_version",
                    "Board terminal notification skipped"
                );
                return Ok(());
            }
            Some(_) => {}
            None => {
                debug!(
                    task_id = %id,
                    tracked_version,
                    root_state = state,
                    root_version = version,
                    skip_reason = "untracked",
                    "Board terminal notification skipped"
                );
                return Ok(());
            }
        }
        let delivery = format!("work:{id}:{epoch}:{state}:{version}");
        if let Err(error) = self
            .router
            .route_board_delivery(&delivery, &format!("Board task #{id} {state}. {text}"))
            .await
        {
            warn!(
                task_id = %id,
                tracked_version,
                epoch,
                root_state = state,
                root_version = version,
                delivery_id = %delivery,
                %error,
                "Board terminal notification delivery failed"
            );
            return Err(error);
        }
        self.mode.forget_board_task(id, version);
        info!(
            task_id = %id,
            tracked_version,
            epoch,
            root_state = state,
            root_version = version,
            delivery_id = %delivery,
            tracking_cleared = !self.mode.has_board_task(id),
            "Board terminal notification delivered"
        );
        Ok(())
    }

    async fn consume(&mut self) -> Result<(), String> {
        loop {
            let client = self.work.client.clone();
            let current_cursor = self.cursor.clone();
            let events = client.events(&current_cursor);
            tokio::pin!(events);
            let page = loop {
                tokio::select! {
                    biased;
                    Some(departure) = self.scheduler.join_next(), if self.scheduler.has_jobs() => {
                        Self::log_departure(&departure);
                        if let Some(id) = departure.key {
                            self.scheduler.remove(&id);
                        }
                        // A freed slot may immediately claim the next ready task
                        // without dropping the pending event request.
                        self.reconcile().await?;
                    }
                    _ = self.work.progress.notified() => self.notify_ui().await,
                    result = &mut events => break result,
                }
            };
            let page = match page {
                Ok(page) => page,
                Err(error) if error.contains("invalid_cursor") => {
                    warn!("Board cursor invalid, refreshing baseline");
                    self.cursor = self.work.client.cursor().await?;
                    self.reconcile().await?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if !page.events.is_empty() {
                self.notify_ui().await;
            }
            if self.owner.is_some() {
                for event in &page.events {
                    let root = &event["message"];
                    if root["channel"] != CHANNEL {
                        continue;
                    }
                    let task = &root["task"];
                    if let (Some(id), Some(epoch)) = (root["id"].as_str(), task["epoch"].as_u64()) {
                        self.scheduler.cancel_where(|key, current| {
                            key == id
                                && (epoch > *current
                                    || (epoch == *current && task["state"] != "claimed"))
                        });
                        if matches!(
                            task["state"].as_str(),
                            Some("completed" | "blocked" | "failed" | "canceled")
                        ) {
                            self.notify_terminal(id).await?;
                        }
                    }
                }
            }
            // Advance only after required inbox deliveries are acknowledged.
            self.cursor = page.cursor;
            self.reconcile().await?;
        }
    }

    async fn notify_ui(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let targets = ui.board_update_targets();
        let _ = peri_time::timeout(Duration::from_millis(100), async {
            for target in targets {
                if let Err(error) = target
                    .send_notification("board/changed", json!({"sessionId":self.session}))
                    .await
                {
                    tracing::debug!(%error, "Board view no longer available");
                }
            }
        })
        .await;
    }
}

#[async_trait::async_trait]
impl Backend for Driver {
    type Session = ();

    fn name(&self) -> &'static str {
        "board"
    }

    async fn connect(&mut self) -> Result<(), String> {
        if self.reconnect {
            self.work.client.0.clone().reconnect_board().await?;
        }
        self.reconnect = true;
        Ok(())
    }

    async fn refresh(&mut self, _: &mut ()) -> Result<(), String> {
        self.reconcile().await
    }

    async fn drive(&mut self, _: ()) {
        if let Err(error) = self.consume().await {
            warn!(%error, "Board event loop interrupted");
        }
    }

    async fn set_ready(&mut self, ready: bool) -> Result<(), String> {
        self.connected
            .store(ready && self.owner.is_some(), Ordering::Release);
        Ok(())
    }

    async fn on_shutdown(&mut self, timeout: Duration) -> usize {
        let drained = self
            .scheduler
            .drain(timeout, |d| Self::log_departure(&d))
            .await;
        if drained.drained {
            0
        } else {
            drained.remaining
        }
    }

    fn reconnect_policy(&self) -> ReconnectPolicy {
        ReconnectPolicy::keep()
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "board_consumer/concurrency_test.rs"]
mod concurrency_tests;
