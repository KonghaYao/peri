//! Shared lifecycle primitives for the server tasks a bootstrap entry owns.

use std::time::Duration;

use tokio::task::JoinHandle;

/// Grace period a cancelled server task gets before it is aborted.
const DRAIN_GRACE: Duration = Duration::from_secs(10);

/// Wait for a cancelled server task to finish its graceful shutdown.
pub(super) async fn drain(component: &'static str, task: &mut JoinHandle<Result<(), String>>) {
    drain_with_grace(component, task, DRAIN_GRACE).await;
}

/// Same as [`drain`], with the grace period injected so tests stay fast.
async fn drain_with_grace(
    component: &'static str,
    task: &mut JoinHandle<Result<(), String>>,
    grace: Duration,
) {
    match tokio::time::timeout(grace, &mut *task).await {
        Ok(Ok(Ok(()))) => tracing::debug!(component, "task stopped"),
        Ok(Ok(Err(error))) => tracing::warn!(component, error, "task stopped with an error"),
        Ok(Err(error)) => tracing::warn!(component, error = %error, "task join failed"),
        Err(_) => {
            tracing::warn!(
                component,
                "task did not stop within the grace period; aborting"
            );
            task.abort();
            // Abort only takes effect at the task's next yield point; awaiting
            // once proves the task is reclaimed before the entry tears down.
            let _ = task.await;
        }
    }
}

/// Flatten one finished server task into a diagnosable reason.
pub(super) fn task_end(
    component: &'static str,
    result: Result<Result<(), String>, tokio::task::JoinError>,
) -> String {
    match result {
        Ok(Ok(())) => format!("{component} stopped without an error"),
        Ok(Err(error)) => error,
        Err(error) => format!("{component} task failed: {error}"),
    }
}

#[cfg(test)]
#[path = "tasks_test.rs"]
mod tests;
