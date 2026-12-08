//! Unit tests for the shared bootstrap task lifecycle primitives.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;

use super::{drain_with_grace, task_end};

/// Records when the task future is dropped, i.e. when the abort took effect.
struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn drain_with_grace_aborts_after_the_grace_period() {
    let dropped = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&dropped);
    let mut task: JoinHandle<Result<(), String>> = tokio::spawn(async move {
        let _guard = DropFlag(flag);
        // Ignores graceful cancellation: only the abort can stop this task.
        std::future::pending::<Result<(), String>>().await
    });
    let grace = Duration::from_millis(50);

    let started = Instant::now();
    drain_with_grace("test task", &mut task, grace).await;

    assert!(
        started.elapsed() >= grace,
        "drain returned before the grace period elapsed"
    );
    assert!(
        dropped.load(Ordering::SeqCst),
        "the aborted task must be dropped before drain returns"
    );
    assert!(task.is_finished(), "drain must await the aborted task");
}

#[tokio::test]
async fn task_end_keeps_error_and_join_failure() {
    assert_eq!(
        task_end("test", Ok(Ok(()))),
        "test stopped without an error"
    );

    let error: JoinHandle<Result<(), String>> = tokio::spawn(async { Err("boom".to_owned()) });
    assert_eq!(task_end("test", error.await), "boom");

    let cancelled: JoinHandle<Result<(), String>> =
        tokio::spawn(std::future::pending::<Result<(), String>>());
    cancelled.abort();
    let join_error = cancelled
        .await
        .expect_err("an aborted task must not join successfully");
    assert!(
        task_end("test", Err(join_error)).starts_with("test task failed: "),
        "a join failure must keep the component and the join error"
    );
}
