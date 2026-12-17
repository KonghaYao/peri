//! Session-owned Board consumer. The package arbitrates project and task
//! ownership; this layer owns execution, cancellation and durable MQ delivery.

mod execution;
mod protocol;
mod submit;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::ports::{McpPoolPort, McpResourceSubscription};
use peri_acp_types::session::InboxHandle;
use peri_acp_types::workflow::AgentExecutor;
use peri_agent::session::async_router::AsyncRouter;
use serde_json::json;
use tokio::task::{Id, JoinSet};
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;

use self::execution::{read_only, Execution};
use self::protocol::{Client, Page};
use super::interaction_router::SessionInteractionRouter;

// Local backpressure. The project allowance in BoardClaim can be smaller
// and remains authoritative across concurrent sessions.
const MAX_RUNNING: usize = 16;
const RESCAN: Duration = Duration::from_secs(5);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct BoardTaskConsumer {
    stop: CancellationToken,
    finished: CancellationToken,
    pool: Arc<dyn McpPoolPort>,
    connected: Arc<AtomicBool>,
}

struct Driver {
    work: Execution,
    mode: Arc<CoordinatorMode>,
    ui: Weak<SessionInteractionRouter>,
    session: String,
    stop: CancellationToken,
    connected: Arc<AtomicBool>,
    running: HashMap<Id, Job>,
    jobs: JoinSet<Result<(), String>>,
}

enum Job {
    Work {
        task_id: String,
        actor: String,
        epoch: u64,
        write: bool,
        cancel: CancellationToken,
    },
    Delivery {
        id: String,
        employee: Option<String>,
    },
}

impl Job {
    // All children share one execution root. Multiple readers can coexist.
    // Historical questions count as readers and occupy an employee too.
    fn conflicts(&self, actor: &str, write: bool) -> bool {
        match self {
            Self::Work {
                actor: busy,
                write: writer,
                ..
            } => write || *writer || actor == busy,
            Self::Delivery {
                employee: Some(busy),
                ..
            } => write || actor == busy,
            Self::Delivery { employee: None, .. } => false,
        }
    }
}

impl BoardTaskConsumer {
    pub(crate) async fn start(
        pool: Arc<dyn McpPoolPort>,
        token: String,
        executor: Arc<dyn AgentExecutor>,
        inbox: InboxHandle,
        mode: Arc<CoordinatorMode>,
        session: String,
        ui: Weak<SessionInteractionRouter>,
    ) -> Result<Self, String> {
        let client = Client { pool, token };
        // In particular, do not expose a working BoardPlan tool until the
        // resources/listen stream and initial snapshot have both succeeded.
        let baseline = tokio::time::timeout(Duration::from_secs(20), client.connect())
            .await
            .map_err(|_| "Board consumer initialization timed out".to_owned())??;
        let stop = CancellationToken::new();
        let connected = Arc::new(AtomicBool::new(true));
        let driver = Driver {
            work: Execution {
                client: client.clone(),
                executor,
                router: AsyncRouter::new(inbox),
                shutdown: stop.clone(),
            },
            mode: mode.clone(),
            ui,
            session,
            stop: stop.clone(),
            connected: connected.clone(),
            jobs: JoinSet::new(),
            running: HashMap::new(),
        };
        let mut handle = tokio::spawn(driver.run(baseline));
        // The owner of shutdown outlives any one session/close request. A
        // caller that disconnects mid-drain cannot prevent BoardClose.
        let pool = client.pool.clone();
        let finished = CancellationToken::new();
        let signal = finished.clone().drop_guard();
        let shutdown = stop.clone();
        tokio::spawn(async move {
            let _signal = signal;
            let joined = tokio::select! {
                result = &mut handle => result,
                _ = shutdown.cancelled() => {
                    match tokio::time::timeout(DRAIN_TIMEOUT, &mut handle).await {
                        Ok(result) => result,
                        Err(_) => {
                            warn!("Board consumer did not drain before shutdown");
                            handle.abort();
                            handle.await
                        }
                    }
                }
            };
            shutdown.cancel();
            if let Err(error) = joined {
                warn!(%error, "Board consumer join failed");
            }
            mode.set_board_pending(false);
            if let Err(error) = client.call("BoardClose", json!({})).await {
                warn!(%error, "Board view closure unconfirmed");
            }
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
            && self.connected.load(Ordering::Acquire)
            && self.pool.has_instance("board")
    }

    pub(crate) fn stop(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        self.stop.cancel();
        self.finished.clone().cancelled_owned()
    }
}

impl Drop for BoardTaskConsumer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Driver {
    async fn run(mut self, first: (McpResourceSubscription, Page)) {
        let mut stream = Some(first);
        let mut backoff = Duration::from_millis(200);
        loop {
            let session = match stream.take() {
                Some(initial) => Ok(initial),
                None => tokio::select! {
                    biased;
                    _ = self.stop.cancelled() => break,
                    result = self.work.client.connect() => result,
                },
            };
            match session {
                Ok((stream, page)) => {
                    self.connected.store(true, Ordering::Release);
                    backoff = Duration::from_millis(200);
                    let stop = self.stop.clone();
                    tokio::select! {
                        biased;
                        _ = stop.cancelled() => break,
                        _ = self.consume(stream, page) => {}
                    }
                }
                Err(error) => warn!(%error, "Board subscription unavailable"),
            }
            self.connected.store(false, Ordering::Release);
            if let Err(error) = self.work.client.ready(false).await {
                warn!(%error, "Could not withdraw Board consumer readiness");
            }
            // Live grants continue to renew in separate owned tasks. A
            // reconnection never starts a second copy of a live child.
            tokio::select! {
                _ = self.stop.cancelled() => break,
                _ = tokio::time::sleep(backoff) => {}
            }
            backoff = (backoff * 2).min(RESCAN);
        }
        self.stop.cancel();
        while let Some(result) = self.jobs.join_next_with_id().await {
            self.finished(result);
        }
    }

    async fn consume(&mut self, mut stream: McpResourceSubscription, first: Page) {
        self.scan(first).await;
        let mut refresh = tokio::time::interval(RESCAN);
        refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        refresh.tick().await;
        let mut invalidate = tokio::time::interval(Duration::from_millis(35));
        invalidate.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        invalidate.tick().await;
        let mut dirty = true;
        loop {
            tokio::select! {
                item = stream.next() => {
                    if item.is_none() {
                        return;
                    }
                    dirty = true;
                    continue;
                }
                Some(result) = self.jobs.join_next_with_id(), if !self.jobs.is_empty() => {
                    self.finished(result);
                    dirty = true;
                    continue;
                }
                _ = invalidate.tick(), if dirty => {}
                _ = refresh.tick() => {}
            }
            if dirty {
                self.notify_ui().await;
                dirty = false;
            }
            let before_poll = self.mode.board_wait_updates();
            match self.work.client.poll().await {
                Ok(_) if before_poll.is_some_and(|rx| rx.has_changed().unwrap_or(false)) => {
                    // A publication committed after this read started. Never
                    // clear a newer pending signal with a stale empty page.
                    dirty = true;
                }
                Ok(page) => self.scan(page).await,
                Err(error) => {
                    warn!(%error, "Board poll failed, rebuilding baseline");
                    return;
                }
            }
        }
    }

    fn finished(&mut self, result: Result<(Id, Result<(), String>), tokio::task::JoinError>) {
        let id = match result {
            Ok((id, result)) => {
                if let Err(error) = result {
                    warn!(%error, "Board execution not acknowledged");
                }
                id
            }
            Err(error) => {
                warn!(%error, "Board task terminated unexpectedly");
                error.id()
            }
        };
        self.running.remove(&id);
    }

    async fn scan(&mut self, page: Page) {
        if self.mode.board_wait_updates().is_some() {
            // A delivery stays present until its durable MQ enqueue or employee
            // reply has been acknowledged. Do not close print in that gap.
            let count = (page.tasks.len() + page.leases.len() + page.deliveries.len())
                .max(usize::from(page.active));
            self.mode
                .set_board_count(u32::try_from(count).unwrap_or(u32::MAX));
        } else {
            self.mode.set_board_pending(page.active);
        }
        for job in self.running.values() {
            if let Job::Work {
                task_id,
                epoch,
                cancel,
                ..
            } = job
            {
                if !page
                    .leases
                    .iter()
                    .any(|lease| lease.task_id == *task_id && lease.epoch == *epoch)
                {
                    cancel.cancel();
                }
            }
        }
        for item in page.deliveries {
            if self.running.len() >= MAX_RUNNING || self.stop.is_cancelled() {
                break;
            }
            let employee = item.employee();
            if self.running.values().any(|entry| {
                matches!(entry, Job::Delivery{id, ..} if id == &item.id)
                    || employee.is_some_and(|actor| entry.conflicts(actor, false))
            }) {
                continue;
            }
            let job = Job::Delivery {
                id: item.id.clone(),
                employee: employee.map(str::to_owned),
            };
            let work = self.work.clone();
            let stop = self.stop.child_token();
            let handle = self
                .jobs
                .spawn(async move { work.deliver(item, stop).await });
            self.running.insert(handle.id(), job);
        }
        for task in page.tasks {
            if self.running.len() >= MAX_RUNNING || self.stop.is_cancelled() {
                break;
            }
            let write = !read_only(&task.kind);
            if self.running.values().any(|entry| {
                matches!(entry, Job::Work { task_id, .. } if task_id == &task.id)
                    || entry.conflicts(&task.actor, write)
            }) {
                continue;
            }
            let claim_id = Uuid::new_v4().to_string();
            let grant = match self.work.client.claim(&task.id, &claim_id).await {
                Ok(Some(grant)) => grant,
                Ok(None) => continue,
                Err(error) => {
                    warn!(%error, task_id = %task.id, "Board claim not granted");
                    continue;
                }
            };
            if write == read_only(&grant.kind)
                || self
                    .running
                    .values()
                    .any(|entry| entry.conflicts(&grant.actor, write))
            {
                // The assignment changed between the snapshot and claim.
                let receipt = json!({"taskId":task.id,"claimId":claim_id,"epoch":grant.epoch});
                if let Err(error) = self.work.client.call("BoardRelease", receipt).await {
                    warn!(%error, "Board changed assignment could not be released");
                }
                continue;
            }
            let cancel = self.stop.child_token();
            let job = Job::Work {
                task_id: task.id,
                actor: grant.actor.clone(),
                epoch: grant.epoch,
                write,
                cancel: cancel.clone(),
            };
            let work = self.work.clone();
            let handle = self
                .jobs
                .spawn(async move { work.run(grant, claim_id, cancel).await });
            self.running.insert(handle.id(), job);
        }
    }

    async fn notify_ui(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        // Invalidation is lossy. Never let a slow view stall scheduling.
        let targets = ui.board_update_targets();
        let _ = tokio::time::timeout(Duration::from_millis(100), async {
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

#[cfg(test)]
mod tests;
