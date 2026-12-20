//! Session-owned Board consumer. The package arbitrates project and task
//! ownership; this layer owns execution, cancellation and durable MQ delivery.

mod execution;
mod protocol;
mod submit;

use std::sync::{Arc, Weak};
use std::time::Duration;

use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::ports::{McpPoolPort, McpResourceSubscription};
use peri_acp_types::session::InboxHandle;
use peri_acp_types::workflow::AgentExecutor;
use peri_agent::session::async_router::AsyncRouter;
use peri_mcp_board::{BoardWake, WakeRole};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use self::execution::Execution;
use self::protocol::{Client, Page};
use super::interaction_router::SessionInteractionRouter;
use super::task_consumer::jobs::{Departure, Scheduler};
use super::task_consumer::runner::{self, Backend, ReconnectPolicy, DRAIN_TIMEOUT};

// Local backpressure. The project allowance in BoardClaim can be smaller
// and remains authoritative across concurrent sessions.
const MAX_RUNNING: usize = 16;
const RESCAN: Duration = Duration::from_secs(5);

pub(crate) struct BoardTaskConsumer {
    stop: CancellationToken,
    finished: CancellationToken,
    #[cfg(test)]
    wake: Option<BoardWake>,
}

struct Driver {
    work: Execution,
    mode: Arc<CoordinatorMode>,
    ui: Weak<SessionInteractionRouter>,
    session: String,
    stop: CancellationToken,
    scheduler: Scheduler<JobKey, Job>,
    wake: Option<BoardWake>,
    initial: Option<(McpResourceSubscription, Option<Page>)>,
}

struct BoardSession {
    stream: McpResourceSubscription,
    baseline: Option<Page>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum JobKey {
    Task(String),
    Delivery(String),
}

enum Job {
    Work { actor: String, epoch: u64 },
    Delivery { employee: Option<String> },
}

impl Job {
    // All children share one execution root. Same-actor work is serialized;
    // historical questions also occupy their employee through the same rule.
    fn conflicts(&self, actor: &str) -> bool {
        match self {
            Self::Work { actor: busy, .. } => peri_mcp_board::actors_conflict(busy, actor),
            Self::Delivery {
                employee: Some(busy),
            } => peri_mcp_board::actors_conflict(busy, actor),
            Self::Delivery { employee: None } => false,
        }
    }
}

impl BoardTaskConsumer {
    /// Legacy test entry point without an explicit window wake lease. It keeps
    /// the full-wake behavior and is compiled only for tests; production hosts
    /// must use [`Self::start_with_wake`].
    #[cfg(test)]
    pub(crate) async fn start(
        pool: Arc<dyn McpPoolPort>,
        token: String,
        executor: Arc<dyn AgentExecutor>,
        inbox: InboxHandle,
        mode: Arc<CoordinatorMode>,
        session: String,
        ui: Weak<SessionInteractionRouter>,
    ) -> Result<Self, String> {
        Self::start_inner(pool, token, executor, inbox, mode, session, ui, None).await
    }

    #[allow(clippy::too_many_arguments)] // 构造参数与既有 start 同源，仅追加显式唤醒租约。
    pub(crate) async fn start_with_wake(
        pool: Arc<dyn McpPoolPort>,
        token: String,
        executor: Arc<dyn AgentExecutor>,
        inbox: InboxHandle,
        mode: Arc<CoordinatorMode>,
        session: String,
        ui: Weak<SessionInteractionRouter>,
        wake: BoardWake,
    ) -> Result<Self, String> {
        Self::start_inner(pool, token, executor, inbox, mode, session, ui, Some(wake)).await
    }

    #[allow(clippy::too_many_arguments)] // 与 start/start_with_wake 共享内部接线。
    async fn start_inner(
        pool: Arc<dyn McpPoolPort>,
        token: String,
        executor: Arc<dyn AgentExecutor>,
        inbox: InboxHandle,
        mode: Arc<CoordinatorMode>,
        session: String,
        ui: Weak<SessionInteractionRouter>,
        wake: Option<BoardWake>,
    ) -> Result<Self, String> {
        let client = Client { pool, token };
        let role = wake
            .as_ref()
            .map_or(WakeRole::LegacyWakeAll, BoardWake::role);
        // Session admission awaits this handshake: owners and explicit legacy
        // fallbacks build a baseline snapshot; observers only subscribe and
        // never poll for wake ownership.
        let initial = match role {
            WakeRole::Observer => {
                let stream = tokio::time::timeout(Duration::from_secs(20), client.subscribe())
                    .await
                    .map_err(|_| "Board consumer initialization timed out".to_owned())??;
                (stream, None)
            }
            WakeRole::Owner | WakeRole::LegacyWakeAll => {
                let (stream, page) =
                    tokio::time::timeout(Duration::from_secs(20), client.connect())
                        .await
                        .map_err(|_| "Board consumer initialization timed out".to_owned())??;
                (stream, Some(page))
            }
        };
        let stop = CancellationToken::new();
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
            scheduler: Scheduler::new(stop.clone(), Some(MAX_RUNNING)),
            wake: wake.clone(),
            initial: Some(initial),
        };
        let mut handle = tokio::spawn(async move {
            let mut driver = driver;
            let cancel = driver.stop.clone();
            runner::run(&mut driver, &cancel).await;
        });
        // The owner of shutdown outlives any one session/close request. A
        // caller that disconnects mid-drain cannot prevent BoardClose.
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
            #[cfg(test)]
            wake,
        })
    }

    pub(crate) fn stop(&self) -> impl std::future::Future<Output = ()> + Send + 'static {
        self.stop.cancel();
        self.finished.clone().cancelled_owned()
    }

    #[cfg(test)]
    pub(crate) fn wake_role(&self) -> WakeRole {
        self.wake
            .as_ref()
            .map_or(WakeRole::LegacyWakeAll, BoardWake::role)
    }
}

impl Drop for BoardTaskConsumer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Driver {
    fn role(&self) -> WakeRole {
        self.wake
            .as_ref()
            .map_or(WakeRole::LegacyWakeAll, BoardWake::role)
    }

    async fn consume(&mut self, mut stream: McpResourceSubscription) {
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
                    // `board://changes` wakes on local mutations and on commits
                    // from other processes; owners always re-poll. Observers
                    // still refresh their window UI and retry the wake lock.
                    if item.is_none() {
                        return;
                    }
                    dirty = true;
                    continue;
                }
                Some(departure) = self.scheduler.join_next(), if self.scheduler.has_jobs() => {
                    self.finished(departure);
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
            if self.role() == WakeRole::Observer {
                let upgraded = self.wake.as_ref().map(BoardWake::try_upgrade);
                if upgraded.is_none() || upgraded == Some(WakeRole::Observer) {
                    continue;
                }
                // Taking ownership (or degrading explicitly to full wake)
                // falls through to a full baseline poll + scan immediately.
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

    fn log_departure(departure: &Departure<JobKey>) {
        match &departure.outcome {
            Ok(Ok(())) => {}
            Ok(Err(error)) => warn!(%error, "Board execution not acknowledged"),
            Err(error) => warn!(%error, "Board task terminated unexpectedly"),
        }
    }

    fn finished(&mut self, departure: Departure<JobKey>) {
        Self::log_departure(&departure);
        if let Some(key) = departure.key {
            self.scheduler.remove(&key);
            self.scheduler.forget_claim(&key);
        }
    }

    async fn release(&self, task_id: &str, claim_id: &str, epoch: u64) {
        let receipt = json!({"taskId":task_id,"claimId":claim_id,"epoch":epoch});
        if let Err(error) = self.work.client.call("BoardRelease", receipt).await {
            warn!(%error, "Board changed assignment could not be released");
        }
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
        self.scheduler.cancel_where(|key, job| {
            let (JobKey::Task(task_id), Job::Work { epoch, .. }) = (key, job) else {
                return false;
            };
            !page
                .leases
                .iter()
                .any(|lease| lease.task_id == *task_id && lease.epoch == *epoch)
        });
        for item in page.deliveries {
            if !self.scheduler.can_spawn() || self.stop.is_cancelled() {
                break;
            }
            let employee = item.employee();
            if self
                .scheduler
                .is_running(&JobKey::Delivery(item.id.clone()))
                || employee.is_some_and(|actor| {
                    self.scheduler
                        .iter()
                        .any(|(_, entry, _)| entry.conflicts(actor))
                })
            {
                continue;
            }
            let key = JobKey::Delivery(item.id.clone());
            let job = Job::Delivery {
                employee: employee.map(str::to_owned),
            };
            let work = self.work.clone();
            let spawned = self.scheduler.spawn(key, job, move |stop| async move {
                work.deliver(item, stop).await
            });
            debug_assert!(
                spawned,
                "Board delivery preconditions were checked before spawn"
            );
        }
        for task in page.tasks {
            if !self.scheduler.can_spawn() || self.stop.is_cancelled() {
                break;
            }
            let key = JobKey::Task(task.id.clone());
            if self.scheduler.is_running(&key)
                || self
                    .scheduler
                    .iter()
                    .any(|(_, entry, _)| entry.conflicts(&task.actor))
            {
                continue;
            }
            let claim_id = self.scheduler.claim_id(&key);
            let grant = match self.work.client.claim(&task.id, &claim_id).await {
                Ok(Some(grant)) => grant,
                Ok(None) => {
                    self.scheduler.forget_claim(&key);
                    continue;
                }
                Err(error) => {
                    if error.contains("claim_lost") {
                        self.scheduler.forget_claim(&key);
                    }
                    warn!(%error, task_id = %task.id, "Board claim not granted");
                    continue;
                }
            };
            if self
                .scheduler
                .iter()
                .any(|(_, entry, _)| entry.conflicts(&grant.actor))
            {
                // Another local job took the actor between the snapshot and claim.
                self.release(&task.id, &claim_id, grant.epoch).await;
                self.scheduler.forget_claim(&key);
                continue;
            }
            let epoch = grant.epoch;
            let job = Job::Work {
                actor: grant.actor.clone(),
                epoch,
            };
            let work = self.work.clone();
            let run_claim = claim_id.clone();
            let spawned = self
                .scheduler
                .spawn(key.clone(), job, move |cancel| async move {
                    work.run(grant, run_claim, cancel).await
                });
            if !spawned {
                warn!(task_id = %task.id, "Board task was not scheduled");
                self.release(&task.id, &claim_id, epoch).await;
                self.scheduler.forget_claim(&key);
            }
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

#[async_trait::async_trait]
impl Backend for Driver {
    type Session = BoardSession;

    fn name(&self) -> &'static str {
        "board"
    }

    async fn connect(&mut self) -> Result<BoardSession, String> {
        if let Some((stream, baseline)) = self.initial.take() {
            return Ok(BoardSession { stream, baseline });
        }
        if self.role() == WakeRole::Observer {
            return Ok(BoardSession {
                stream: self.work.client.subscribe().await?,
                baseline: None,
            });
        }
        let (stream, page) = self.work.client.connect().await?;
        Ok(BoardSession {
            stream,
            baseline: Some(page),
        })
    }

    async fn refresh(&mut self, session: &mut BoardSession) -> Result<(), String> {
        if let Some(page) = session.baseline.take() {
            self.scan(page).await;
        }
        Ok(())
    }

    async fn drive(&mut self, session: BoardSession) {
        self.consume(session.stream).await;
    }

    async fn on_shutdown(&mut self, timeout: Duration) -> usize {
        self.stop.cancel();
        let drained = self
            .scheduler
            .drain(timeout, |departure| Self::log_departure(&departure))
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
#[path = "board_consumer/window_test.rs"]
mod window_tests;
