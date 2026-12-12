//! Supervision of the server tasks the process must keep alive.
//!
//! A launch mode contributes [`NamedTask`]s; the runner adds the gateway,
//! scheduler and maintenance tasks. [`TaskSet`] owns all of them in one
//! `JoinSet`, and [`TaskSet::supervise`] waits for the shutdown signal or the
//! first required task exit. Cancellation stays in the runner: the token is
//! cancelled once, after supervision ends, and the runner then drains in order.

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::task::{AbortHandle, Id, JoinError, JoinSet};
use tokio::time::Instant;

use super::signal::signal_error;
use super::tasks::{log_task_end, task_end, TaskResult, DRAIN_GRACE};
use super::BootstrapError;

/// Whether the process can keep serving after one task stops.
pub(super) enum TaskRole {
    /// The process depends on this task; an early exit fails the process with
    /// the error channel this function builds.
    Required(fn(String) -> BootstrapError),
    /// The Mini ownership lock. It is required for supervision, but must be
    /// drained only after the in-process hosts have stopped and settled.
    Lock(fn(String) -> BootstrapError),
    /// Maintenance only; an early exit is logged and the process continues.
    Optional,
}

impl TaskRole {
    fn is_required(&self) -> bool {
        matches!(self, Self::Required(_) | Self::Lock(_))
    }

    fn is_lock(&self) -> bool {
        matches!(self, Self::Lock(_))
    }
}

/// One task a launch mode contributes, with the policy its exit follows.
pub(super) struct NamedTask {
    pub(super) component: &'static str,
    pub(super) role: TaskRole,
    pub(super) task: BoxFuture<'static, Result<(), String>>,
}

impl NamedTask {
    pub(super) fn new(
        component: &'static str,
        role: TaskRole,
        task: impl Future<Output = Result<(), String>> + Send + 'static,
    ) -> Self {
        Self {
            component,
            role,
            task: Box::pin(task),
        }
    }
}

/// The task id is the identity. A label is only diagnostic metadata, so two
/// registrations with the same label cannot hide or abort each other.
pub(super) struct TaskSet {
    /// Joining one entry yields `Result<Result<(), String>, JoinError>`, i.e.
    /// [`TaskResult`].
    tasks: JoinSet<Result<(), String>>,
    entries: HashMap<Id, TaskEntry>,
}

struct TaskEntry {
    component: &'static str,
    role: TaskRole,
    abort: AbortHandle,
}

/// One raw completion from the underlying `JoinSet`.
type TaskCompletion = Result<(Id, Result<(), String>), JoinError>;

/// One outcome of [`TaskSet::supervise`].
enum SupervisionEvent<T> {
    /// The injected stop future resolved.
    Trigger(Result<T, BootstrapError>),
    /// A task joined; `None` means the set is empty.
    Exit(Option<TaskCompletion>),
}

/// Cancellation is cooperative. Do not trade the normal shutdown budget
/// for an unbounded wait on a task that has stopped yielding.
const ABORT_GRACE: Duration = Duration::from_secs(1);

impl TaskSet {
    pub(super) fn new() -> Self {
        Self {
            tasks: JoinSet::new(),
            entries: HashMap::new(),
        }
    }

    /// Spawn one task under supervision.
    ///
    /// `JoinSet` owns its tasks and cannot adopt a pre-spawned `JoinHandle`,
    /// so the task is passed as a future; it starts immediately.
    pub(super) fn spawn<F>(&mut self, component: &'static str, role: TaskRole, task: F)
    where
        F: Future<Output = Result<(), String>> + Send + 'static,
    {
        let abort = self.tasks.spawn(task);
        self.entries.insert(
            abort.id(),
            TaskEntry {
                component,
                role,
                abort,
            },
        );
    }

    /// Register a task a launch mode contributed.
    pub(super) fn add(&mut self, task: NamedTask) {
        self.spawn(task.component, task.role, task.task);
    }

    /// Wait for the stop future or the first required task exit.
    ///
    /// An optional task exit is only logged. This function never cancels the
    /// shutdown token or drains tasks: the caller owns that single step.
    pub(super) async fn supervise<F>(&mut self, stop: F) -> Result<(), BootstrapError>
    where
        F: Future<Output = std::io::Result<()>>,
    {
        self.supervise_until(async { signal_outcome(stop.await) })
            .await
    }

    /// Startup and normal operation observe the same required-task exits.
    pub(super) async fn supervise_until<T>(
        &mut self,
        trigger: impl Future<Output = Result<T, BootstrapError>>,
    ) -> Result<T, BootstrapError> {
        let mut trigger = std::pin::pin!(trigger);
        loop {
            let event = tokio::select! {
                biased;
                exit = self.tasks.join_next_with_id() => SupervisionEvent::Exit(exit),
                result = &mut trigger => SupervisionEvent::Trigger(result),
            };
            match event {
                SupervisionEvent::Trigger(result) => return result,
                SupervisionEvent::Exit(Some(exit)) => {
                    let (id, result) = joined_result(exit);
                    let Some(entry) = self.entries.remove(&id) else {
                        tracing::warn!(task = %id, "joined a task outside the supervised set");
                        continue;
                    };
                    let reason = task_end(entry.component, result);
                    match entry.role {
                        TaskRole::Required(failure) | TaskRole::Lock(failure) => {
                            return Err(failure(reason))
                        }
                        TaskRole::Optional => {
                            tracing::warn!(
                                component = entry.component,
                                reason,
                                "optional task exited; the process continues"
                            );
                        }
                    }
                }
                SupervisionEvent::Exit(None) => {
                    // No task can end the run now; the signal is the only exit.
                    return trigger.await;
                }
            }
        }
    }

    /// Stop the ingress and producers before stopping session hosts.
    pub(super) async fn drain_required(&mut self) -> Result<(), BootstrapError> {
        self.drain_matching(|role| role.is_required() && !role.is_lock(), DRAIN_GRACE)
            .await
    }

    pub(super) async fn drain_lock(&mut self) -> Result<(), BootstrapError> {
        self.drain_matching(TaskRole::is_lock, DRAIN_GRACE).await
    }

    pub(super) async fn drain_all(&mut self) -> Result<(), BootstrapError> {
        self.drain_matching(|_| true, DRAIN_GRACE).await
    }

    /// Each phase has one absolute deadline. Collect every completion,
    /// including a lock failure racing the signal, and keep the first required
    /// failure for the process exit status. Other phases are still attempted.
    async fn drain_matching(
        &mut self,
        keep: impl Fn(&TaskRole) -> bool,
        grace: Duration,
    ) -> Result<(), BootstrapError> {
        let mut deadline = Instant::now() + grace;
        let mut aborting = false;
        let mut outcome = Ok(());
        while self.entries.values().any(|entry| keep(&entry.role)) {
            match tokio::time::timeout_at(deadline, self.tasks.join_next_with_id()).await {
                Ok(Some(exit)) => {
                    let (id, result) = joined_result(exit);
                    let Some(entry) = self.entries.remove(&id) else {
                        tracing::warn!(task = %id, "joined an unregistered task during drain");
                        continue;
                    };
                    if matches!(result, Ok(Ok(()))) {
                        log_task_end(entry.component, result);
                    } else {
                        outcome = outcome.and(entry.failure(task_end(entry.component, result)));
                    }
                }
                Ok(None) => {
                    return outcome.and(Err(BootstrapError::Shutdown(
                        "lost supervision of outstanding tasks".to_owned(),
                    )));
                }
                Err(_) if aborting => {
                    tracing::error!("tasks did not acknowledge abort before the deadline");
                    return outcome.and(Err(BootstrapError::Shutdown(
                        "task cancellation was not confirmed".to_owned(),
                    )));
                }
                Err(_) => {
                    for entry in self.entries.values().filter(|entry| keep(&entry.role)) {
                        entry.abort.abort();
                        outcome = outcome.and(entry.failure(format!(
                            "{} exceeded its {grace:?} drain budget",
                            entry.component
                        )));
                    }
                    aborting = true;
                    deadline = Instant::now() + ABORT_GRACE;
                }
            }
        }
        outcome
    }
}

impl TaskEntry {
    fn failure(&self, reason: String) -> Result<(), BootstrapError> {
        tracing::warn!(component = self.component, %reason, "task drain failed");
        match self.role {
            TaskRole::Required(failure) | TaskRole::Lock(failure) => Err(failure(reason)),
            TaskRole::Optional => Ok(()),
        }
    }
}

/// Fold a `JoinSet` completion into the shared task result channel.
fn joined_result(exit: TaskCompletion) -> (Id, TaskResult) {
    match exit {
        Ok((id, output)) => (id, Ok(output)),
        Err(error) => (error.id(), Err(error)),
    }
}

/// Keep the signal branch's existing error and log semantics.
pub(super) fn signal_outcome(result: std::io::Result<()>) -> Result<(), BootstrapError> {
    match result {
        Ok(()) => {
            tracing::info!("shutdown signal received");
            Ok(())
        }
        Err(error) => Err(signal_error(error)),
    }
}

#[cfg(test)]
#[path = "supervise_test.rs"]
mod tests;
