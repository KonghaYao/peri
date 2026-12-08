//! Shared lifecycle primitives for the server tasks a bootstrap entry owns.

use std::time::Duration;

use tokio::task::JoinError;

/// Grace period a cancelled server task gets before it is aborted.
pub(super) const DRAIN_GRACE: Duration = Duration::from_secs(10);

/// The result channel of one server task, kept as one alias for supervision and
/// its tests.
pub(super) type TaskResult = Result<Result<(), String>, JoinError>;

/// Flatten one finished server task into a diagnosable reason.
pub(super) fn task_end(component: &'static str, result: TaskResult) -> String {
    match result {
        Ok(Ok(())) => format!("{component} stopped without an error"),
        Ok(Err(error)) => error,
        Err(error) => format!("{component} task failed: {error}"),
    }
}

/// Report one finished server task at the level its outcome warrants.
pub(super) fn log_task_end(component: &'static str, result: TaskResult) {
    match result {
        Ok(Ok(())) => tracing::debug!(component, "task stopped"),
        Ok(Err(error)) => tracing::warn!(component, error, "task stopped with an error"),
        Err(error) => tracing::warn!(component, error = %error, "task join failed"),
    }
}

#[cfg(test)]
#[path = "tasks_test.rs"]
mod tests;
