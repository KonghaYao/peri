//! Supervision tests with fake tasks; no database, engine or HTTP server.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{TaskRole, TaskSet};
use crate::bootstrap::BootstrapError;

/// Records when the task future is dropped, i.e. when the abort took effect.
struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn a_required_task_exit_is_a_process_failure() {
    let mut tasks = TaskSet::new();
    let (release, wait) = oneshot::channel();
    tasks.spawn(
        "automation scheduler",
        TaskRole::Required(BootstrapError::Scheduler),
        async move {
            let _ = wait.await;
            Err("tick loop panicked".to_owned())
        },
    );
    release.send(()).expect("the task is listening");

    let outcome = tasks
        .supervise(std::future::pending::<std::io::Result<()>>())
        .await;
    match outcome {
        Err(BootstrapError::Scheduler(reason)) => assert_eq!(reason, "tick loop panicked"),
        other => panic!("expected the scheduler channel, got {other:?}"),
    }
}

#[tokio::test]
async fn signal_resolves_without_a_task_exit() {
    let mut tasks = TaskSet::new();
    let shutdown = CancellationToken::new();
    let running = shutdown.clone();
    tasks.spawn(
        "gateway",
        TaskRole::Required(BootstrapError::Gateway),
        async move {
            running.cancelled().await;
            Ok(())
        },
    );

    let outcome = tasks
        .supervise(std::future::ready(Ok::<(), std::io::Error>(())))
        .await;
    assert!(
        outcome.is_ok(),
        "the signal branch must win without a task exit"
    );

    shutdown.cancel();
    tasks.drain_required().await.expect("gateway drained");
}

#[tokio::test]
async fn drain_aborts_a_task_that_ignores_cancellation() {
    let dropped = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&dropped);
    let mut tasks = TaskSet::new();
    tasks.spawn("allocator trim", TaskRole::Optional, async move {
        let _guard = DropFlag(flag);
        // Ignores graceful cancellation: only the abort can stop this task.
        std::future::pending::<Result<(), String>>().await
    });
    tokio::task::yield_now().await;
    let grace = Duration::from_millis(50);

    let started = Instant::now();
    tasks
        .drain_matching(|_| true, grace)
        .await
        .expect("optional task stopped");

    assert!(
        started.elapsed() >= grace,
        "drain returned before the grace period elapsed"
    );
    assert!(
        dropped.load(Ordering::SeqCst),
        "the aborted task must be dropped before drain returns"
    );
}

#[tokio::test]
async fn an_optional_task_exit_does_not_stop_the_process() {
    let ended = Arc::new(AtomicBool::new(false));
    let finished = Arc::clone(&ended);
    let mut tasks = TaskSet::new();
    tasks.spawn("allocator trim", TaskRole::Optional, async move {
        finished.store(true, Ordering::SeqCst);
        Err("trim failed".to_owned())
    });
    tasks.spawn(
        "gateway",
        TaskRole::Required(BootstrapError::Gateway),
        std::future::pending::<Result<(), String>>(),
    );
    while !ended.load(Ordering::SeqCst) {
        tokio::task::yield_now().await;
    }

    let outcome = tasks
        .supervise(async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok(())
        })
        .await;
    assert!(
        outcome.is_ok(),
        "an optional task exit must not fail the process"
    );
}

#[tokio::test(start_paused = true)]
async fn required_drain_shares_a_deadline_and_preserves_the_timeout() {
    let mut tasks = TaskSet::new();
    let mut flags = Vec::new();
    for _ in 0..8 {
        let dropped = Arc::new(AtomicBool::new(false));
        flags.push(Arc::clone(&dropped));
        let guard = DropFlag(dropped);
        tasks.spawn(
            "worker",
            TaskRole::Required(BootstrapError::Gateway),
            async move {
                let _guard = guard;
                std::future::pending::<Result<(), String>>().await
            },
        );
    }
    let start = tokio::time::Instant::now();
    let error = tasks
        .drain_required()
        .await
        .expect_err("timeout must be visible");
    assert!(matches!(error, BootstrapError::Gateway(_)));
    assert!(tokio::time::Instant::now() - start <= super::DRAIN_GRACE + super::ABORT_GRACE);
    assert!(flags.iter().all(|flag| flag.load(Ordering::SeqCst)));
    assert!(tasks.entries.is_empty());
}

#[tokio::test(start_paused = true)]
async fn lost_lock_during_drain_is_an_exit_error() {
    let mut tasks = TaskSet::new();
    tasks.spawn("lock", TaskRole::Lock(BootstrapError::ProcessLock), async {
        Err("ownership lost".to_owned())
    });
    tasks.spawn(
        "gateway",
        TaskRole::Required(BootstrapError::Gateway),
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            Ok(())
        },
    );
    assert!(matches!(
        tasks.drain_required().await,
        Err(BootstrapError::ProcessLock(_))
    ));
    tasks.drain_lock().await.expect("already joined");
    assert!(tasks.entries.is_empty());
}

#[tokio::test]
async fn draining_producers_does_not_abort_the_ownership_monitor() {
    let mut tasks = TaskSet::new();
    let lock = CancellationToken::new();
    let waiting = lock.clone();
    tasks.spawn(
        "lock",
        TaskRole::Lock(BootstrapError::ProcessLock),
        async move {
            waiting.cancelled().await;
            Ok(())
        },
    );
    tasks.spawn(
        "gateway",
        TaskRole::Required(BootstrapError::Gateway),
        async { Ok(()) },
    );
    tasks.drain_required().await.expect("gateway drained");
    assert_eq!(tasks.entries.len(), 1);
    lock.cancel();
    tasks.drain_lock().await.expect("ownership released");
    assert!(tasks.entries.is_empty());
}
