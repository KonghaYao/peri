//! 共享任务调度原语的并发上限、取消、归属、drain 与幂等语义。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{oneshot, Semaphore};
use tokio_util::sync::CancellationToken;

use super::{select_cancel, Scheduler};

struct DropCounter(Arc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn spawn_enforces_limit_and_releases_slot_after_remove() {
    let mut scheduler: Scheduler<&'static str, ()> =
        Scheduler::new(CancellationToken::new(), Some(2));
    let gate = Arc::new(Semaphore::new(0));
    let started = Arc::new(AtomicUsize::new(0));
    for key in ["a", "b"] {
        let gate = Arc::clone(&gate);
        let started = Arc::clone(&started);
        assert!(scheduler.spawn(key, (), move |_cancel| async move {
            started.fetch_add(1, Ordering::SeqCst);
            let _permit = gate.acquire().await.expect("gate stays open");
            Ok(())
        }));
    }
    assert!(!scheduler.can_spawn());
    assert!(!scheduler.spawn("c", (), |_| async { Ok(()) }));

    gate.add_permits(1);
    let first = scheduler.join_next().await.expect("one job completes");
    let key = first.key.expect("running key");
    assert!(scheduler.remove(&key));
    assert!(scheduler.can_spawn());
    assert!(scheduler.spawn("c", (), |_| async { Ok(()) }));

    gate.add_permits(4);
    let mut completed = 1;
    while scheduler.has_jobs() {
        let departure = scheduler
            .join_next()
            .await
            .expect("remaining job completes");
        if let Some(key) = departure.key {
            scheduler.remove(&key);
        }
        completed += 1;
    }
    assert_eq!(completed, 3);
    assert_eq!(started.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn duplicate_key_is_rejected_and_job_runs_once() {
    let mut scheduler: Scheduler<&'static str, ()> = Scheduler::new(CancellationToken::new(), None);
    let runs = Arc::new(AtomicUsize::new(0));
    let job_runs = Arc::clone(&runs);
    assert!(scheduler.spawn("same", (), move |_| async move {
        job_runs.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }));
    let duplicate_runs = Arc::clone(&runs);
    assert!(!scheduler.spawn("same", (), move |_| async move {
        duplicate_runs.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }));

    let departure = scheduler.join_next().await.expect("job completes");
    assert_eq!(departure.key, Some("same"));
    assert!(matches!(departure.outcome, Ok(Ok(()))));
    assert!(scheduler.remove(&"same"));
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cancel_where_and_retain_running_cancel_child_jobs() {
    let root = CancellationToken::new();
    let mut scheduler: Scheduler<&'static str, u8> = Scheduler::new(root, None);
    let dropped = Arc::new(AtomicUsize::new(0));
    for (key, meta) in [("keep", 1u8), ("stale", 2u8)] {
        let dropped = Arc::clone(&dropped);
        assert!(scheduler.spawn(key, meta, move |cancel| async move {
            let _guard = DropCounter(dropped);
            cancel.cancelled().await;
            Ok(())
        }));
    }

    assert_eq!(scheduler.cancel_where(|_, meta| *meta == 2), 1);
    let stale = scheduler.join_next().await.expect("stale job stops");
    assert_eq!(stale.key, Some("stale"));
    assert!(matches!(stale.outcome, Ok(Ok(()))));
    assert!(scheduler.remove(&"stale"));
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    assert!(scheduler.is_running(&"keep"));

    scheduler.retain_running(|key| *key != "keep");
    assert!(!scheduler.is_running(&"keep"));
    let keep = scheduler.join_next().await.expect("keep job stops");
    assert_eq!(keep.key, None);
    assert!(matches!(keep.outcome, Ok(Ok(()))));
    assert_eq!(dropped.load(Ordering::SeqCst), 2);
    assert!(!scheduler.has_jobs());
}

#[tokio::test]
async fn root_cancel_propagates_to_child_tokens() {
    let root = CancellationToken::new();
    let mut scheduler: Scheduler<u8, ()> = Scheduler::new(root.clone(), None);
    assert!(scheduler.spawn(1, (), |cancel| async move {
        cancel.cancelled().await;
        Ok(())
    }));
    root.cancel();
    let departure = scheduler.join_next().await.expect("child job stops");
    assert_eq!(departure.key, Some(1));
    assert!(matches!(departure.outcome, Ok(Ok(()))));
}

#[tokio::test]
async fn select_cancel_drops_pending_work() {
    let cancel = CancellationToken::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let (started_tx, started_rx) = oneshot::channel();
    let work = {
        let dropped = Arc::clone(&dropped);
        async move {
            let _guard = DropFlag(dropped);
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        }
    };
    let trigger = cancel.clone();
    let (result, ()) = tokio::join!(select_cancel(&cancel, work), async move {
        started_rx.await.expect("work started");
        trigger.cancel();
    });
    assert!(result.is_none());
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn job_ownership_survives_reconnect_and_releases_on_remove() {
    let mut scheduler: Scheduler<&'static str, u8> =
        Scheduler::new(CancellationToken::new(), Some(1));
    let gate = Arc::new(Semaphore::new(0));
    let job_gate = Arc::clone(&gate);
    assert!(scheduler.spawn("task-1", 7, move |_cancel| async move {
        let _permit = job_gate.acquire().await.expect("gate stays open");
        Ok(())
    }));

    // A rebuilt subscription/baseline scan reuses the same scheduler and sees
    // the live job still owning its key and concurrency slot.
    assert!(scheduler.is_running(&"task-1"));
    assert!(!scheduler.can_spawn());
    assert!(!scheduler.spawn("task-2", 8, |_| async { Ok(()) }));

    gate.add_permits(1);
    let departure = scheduler.join_next().await.expect("running job completes");
    assert_eq!(departure.key, Some("task-1"));
    // Completion keeps the registration until the adapter removes it.
    assert!(scheduler.is_running(&"task-1"));
    assert!(scheduler.remove(&"task-1"));
    assert!(scheduler.can_spawn());
    assert!(scheduler.spawn("task-2", 8, |_| async { Ok(()) }));
    let drained = scheduler.drain(Duration::from_secs(1), |_| {}).await;
    assert!(drained.drained);
}

#[tokio::test(start_paused = true)]
async fn drain_waits_for_completion_and_aborts_on_timeout() {
    let mut scheduler: Scheduler<&'static str, ()> = Scheduler::new(CancellationToken::new(), None);
    let observed = Arc::new(AtomicUsize::new(0));
    let job_observed = Arc::clone(&observed);
    assert!(scheduler.spawn("cancel", (), move |cancel| async move {
        cancel.cancelled().await;
        job_observed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }));
    assert_eq!(scheduler.cancel_where(|_, _| true), 1);
    let mut departures = 0;
    let outcome = scheduler
        .drain(Duration::from_secs(5), |_| departures += 1)
        .await;
    assert!(outcome.drained);
    assert_eq!(outcome.remaining, 0);
    assert_eq!(departures, 1);
    assert_eq!(observed.load(Ordering::SeqCst), 1);
    assert!(!scheduler.has_jobs());

    let mut scheduler: Scheduler<&'static str, ()> = Scheduler::new(CancellationToken::new(), None);
    assert!(scheduler.spawn("hang", (), |_| async {
        std::future::pending::<Result<(), String>>().await
    }));
    let start = tokio::time::Instant::now();
    let mut aborted = 0;
    let outcome = scheduler
        .drain(Duration::from_secs(5), |_| aborted += 1)
        .await;
    assert!(!outcome.drained);
    assert_eq!(outcome.remaining, 1);
    assert_eq!(aborted, 1);
    assert_eq!(start.elapsed(), Duration::from_secs(5));
    assert!(!scheduler.has_jobs());
}

#[tokio::test]
async fn claim_ids_are_stable_until_forgotten_or_pruned() {
    let mut scheduler: Scheduler<String, ()> = Scheduler::new(CancellationToken::new(), None);
    let task = "task".to_owned();
    let other = "other".to_owned();
    let first = scheduler.claim_id(&task);
    assert_eq!(first, scheduler.claim_id(&task));
    let other_id = scheduler.claim_id(&other);
    assert_ne!(first, other_id);

    scheduler.retain_claims(|key| key.as_str() == "task");
    assert_eq!(scheduler.claim_id(&task), first);
    assert_ne!(scheduler.claim_id(&other), other_id);
    assert_eq!(scheduler.forget_claim(&task), Some(first.clone()));
    assert_ne!(scheduler.claim_id(&task), first);
}
