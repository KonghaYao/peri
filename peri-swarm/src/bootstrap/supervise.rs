//! Supervision of the server tasks the process must keep alive.
//!
//! A launch mode contributes [`NamedTask`]s; the runner adds the gateway,
//! scheduler and maintenance tasks. [`TaskSet`] owns all of them in one
//! `JoinSet`, and [`TaskSet::supervise`] waits for the shutdown signal or the
//! first required task exit. Cancellation stays in the runner: the token is
//! cancelled once, after supervision ends, and the runner then drains in order.

use std::future::Future;
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::task::{AbortHandle, Id, JoinError, JoinSet};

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

/// Every server task the process owns, kept in registration order.
pub(super) struct TaskSet {
    /// Joining one entry yields `Result<Result<(), String>, JoinError>`, i.e.
    /// [`TaskResult`].
    tasks: JoinSet<Result<(), String>>,
    entries: Vec<TaskEntry>,
}

struct TaskEntry {
    id: Id,
    component: &'static str,
    role: TaskRole,
    abort: AbortHandle,
}

/// One raw completion from the underlying `JoinSet`.
type TaskCompletion = Result<(Id, Result<(), String>), JoinError>;

/// One outcome of [`TaskSet::supervise`].
enum SupervisionEvent {
    /// The injected stop future resolved.
    Signal(std::io::Result<()>),
    /// A task joined; `None` means the set is empty.
    Exit(Option<TaskCompletion>),
}

/// One outcome of waiting for a specific task to join.
enum Joined {
    Target(TaskResult),
    /// The task set is empty, so the target can no longer be awaited.
    Gone,
    /// The grace period elapsed before the target joined.
    TimedOut,
}

impl TaskSet {
    pub(super) fn new() -> Self {
        Self {
            tasks: JoinSet::new(),
            entries: Vec::new(),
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
        self.entries.push(TaskEntry {
            id: abort.id(),
            component,
            role,
            abort,
        });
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
        let mut stop = std::pin::pin!(stop);
        loop {
            let event = tokio::select! {
                result = &mut stop => SupervisionEvent::Signal(result),
                exit = self.tasks.join_next_with_id() => SupervisionEvent::Exit(exit),
            };
            match event {
                SupervisionEvent::Signal(result) => return signal_outcome(result),
                SupervisionEvent::Exit(Some(exit)) => {
                    let (id, result) = joined_result(exit);
                    let Some(entry) = self.take_entry(id) else {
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
                    return signal_outcome((&mut stop).await);
                }
            }
        }
    }

    /// Drain every required task except the Mini ownership lock.
    pub(super) async fn drain_required(&mut self) {
        self.drain_matching(|role| role.is_required() && !role.is_lock(), DRAIN_GRACE)
            .await;
    }

    /// Drain the Mini ownership lock after hosts have stopped and settled.
    pub(super) async fn drain_lock(&mut self) {
        self.drain_matching(TaskRole::is_lock, DRAIN_GRACE).await;
    }

    /// Drain every task still registered, in registration order.
    pub(super) async fn drain_all(&mut self) {
        self.drain_matching(|_| true, DRAIN_GRACE).await;
    }

    #[cfg(test)]
    pub(super) async fn drain_all_with_grace(&mut self, grace: Duration) {
        self.drain_matching(|_| true, grace).await;
    }

    async fn drain_matching(&mut self, keep: impl Fn(&TaskRole) -> bool, grace: Duration) {
        // Component labels are unique per process; the gateway label is chosen
        // by the mode, so one set never registers the same label twice.
        let components: Vec<&'static str> = self
            .entries
            .iter()
            .filter(|entry| keep(&entry.role))
            .map(|entry| entry.component)
            .collect();
        for component in components {
            self.drain(component, grace).await;
        }
    }

    /// Wait for one task to stop, then abort it if the grace period elapses.
    async fn drain(&mut self, component: &'static str, grace: Duration) {
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.component == component)
        else {
            // Joined while an earlier component was draining; already reported.
            return;
        };
        let entry = self.entries.remove(index);
        let deadline = tokio::time::Instant::now() + grace;
        match self.join_until(entry.id, deadline).await {
            Joined::Target(result) => log_task_end(entry.component, result),
            Joined::TimedOut => {
                tracing::warn!(
                    component = entry.component,
                    "task did not stop within the grace period; aborting"
                );
                entry.abort.abort();
                // Abort only takes effect at the task's next yield point;
                // awaiting the join proves it is reclaimed before teardown.
                self.join_aborted(entry.id, entry.component).await;
            }
            Joined::Gone => tracing::warn!(
                component = entry.component,
                "task set drained before this task was joined"
            ),
        }
    }

    /// Join tasks until `id` finishes or `deadline` passes. Other completions
    /// are reported immediately so a shared cancellation does not hide them.
    async fn join_until(&mut self, id: Id, deadline: tokio::time::Instant) -> Joined {
        loop {
            match tokio::time::timeout_at(deadline, self.tasks.join_next_with_id()).await {
                Ok(Some(Ok((joined, output)))) => {
                    if joined == id {
                        return Joined::Target(Ok(output));
                    }
                    self.report(joined, Ok(output));
                }
                Ok(Some(Err(error))) => {
                    let joined = error.id();
                    if joined == id {
                        return Joined::Target(Err(error));
                    }
                    self.report(joined, Err(error));
                }
                Ok(None) => return Joined::Gone,
                Err(_) => return Joined::TimedOut,
            }
        }
    }

    /// Await an aborted task so the entry never tears down a running task.
    async fn join_aborted(&mut self, id: Id, component: &'static str) {
        loop {
            match self.tasks.join_next_with_id().await {
                Some(Ok((joined, output))) => {
                    if joined == id {
                        log_task_end(component, Ok(output));
                        return;
                    }
                    self.report(joined, Ok(output));
                }
                Some(Err(error)) => {
                    let joined = error.id();
                    if joined == id {
                        log_task_end(component, Err(error));
                        return;
                    }
                    self.report(joined, Err(error));
                }
                None => return,
            }
        }
    }

    fn report(&mut self, id: Id, result: TaskResult) {
        match self.take_entry(id) {
            Some(entry) => log_task_end(entry.component, result),
            None => tracing::warn!(task = %id, "joined a task that is no longer registered"),
        }
    }

    fn take_entry(&mut self, id: Id) -> Option<TaskEntry> {
        let index = self.entries.iter().position(|entry| entry.id == id)?;
        Some(self.entries.remove(index))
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
fn signal_outcome(result: std::io::Result<()>) -> Result<(), BootstrapError> {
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
