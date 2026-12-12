//! Deterministic replica failure, delayed acknowledgement and shutdown scenarios.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct PausedTarget {
    calls: AtomicUsize,
    entered: Notify,
    resume: Notify,
    stall_all: bool,
}

#[async_trait]
impl DeliveryTargets for PausedTarget {
    async fn create_session(&self, command: CreateSessionCommand) -> Result<String, SwarmError> {
        let index = self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        if index == 0 || self.stall_all {
            self.resume.notified().await;
        }
        Ok(command.logical_id.as_str().to_owned())
    }

    async fn session_state(&self, _: &LogicalId) -> Result<SessionState, SwarmError> {
        panic!("unexpected existing-session delivery");
    }

    async fn accept_turn(
        &self,
        _: &LogicalId,
        _: crate::domain::InputSubmission,
    ) -> Result<(), SwarmError> {
        panic!("unexpected existing-session delivery");
    }
}

async fn setup(
    count: usize,
    blocked: bool,
) -> (
    Arc<MemorySwarmStore>,
    Arc<PausedTarget>,
    Scheduler,
    tempfile::TempDir,
) {
    let store = Arc::new(MemorySwarmStore::new());
    let targets = Arc::new(PausedTarget {
        stall_all: blocked,
        ..Default::default()
    });
    let root = workspace();
    let runner = Scheduler::new(
        targets.clone(),
        store.clone(),
        root.path().to_path_buf(),
        config(2),
    );
    store
        .create_automation(automation(
            "auto_a",
            periodic(),
            i64::MAX,
            new_session_target(),
        ))
        .await
        .unwrap();
    for _ in 0..count {
        store
            .create_invocation(queued_invocation("auto_a", None))
            .await
            .unwrap();
    }
    (store, targets, runner, root)
}

#[tokio::test(start_paused = true)]
async fn a_stalled_session_does_not_hold_the_rest_of_the_batch() {
    let (store, targets, runner, _root) = setup(2, false).await;
    let tick = runner.run_once(NOW);
    tokio::pin!(tick);
    tokio::select! {
        _ = targets.entered.notified() => {}
        result = &mut tick => panic!("tick completed before release: {result:?}"),
    }
    assert_eq!(targets.calls.load(Ordering::SeqCst), 2);
    let history = invocations(&store, "auto_a").await;
    assert_eq!(
        history
            .iter()
            .filter(|row| row.status == InvocationStatus::Completed)
            .count(),
        1
    );
    targets.resume.notify_one();
    tick.await.unwrap();
    assert!(invocations(&store, "auto_a")
        .await
        .iter()
        .all(|row| row.status == InvocationStatus::Completed));
}

#[tokio::test(start_paused = true)]
async fn timeout_is_bounded_and_consumes_the_retry_budget() {
    let (store, targets, runner, _root) = setup(1, true).await;
    let start = tokio::time::Instant::now();
    runner.run_once(NOW).await.unwrap();
    assert!(start.elapsed() < config(2).lease);
    let pending = &invocations(&store, "auto_a").await[0];
    assert_eq!(pending.status, InvocationStatus::Queued);
    assert_eq!(pending.claimed_by, None);
    runner.run_once(NOW + 120).await.unwrap();
    let failed = &invocations(&store, "auto_a").await[0];
    assert_eq!(failed.status, InvocationStatus::Failed);
    assert_eq!(
        failed.error.as_ref().unwrap().code,
        "delivery_attempts_exhausted"
    );
    assert_eq!(targets.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn late_release_cannot_unclaim_a_replacement_in_the_same_scheduler() {
    let (store, targets, runner, _root) = setup(1, true).await;
    let first = runner.run_once(NOW);
    tokio::pin!(first);
    tokio::select! {
        _ = targets.entered.notified() => {}
        result = &mut first => panic!("first lease completed: {result:?}"),
    }
    let old = invocations(&store, "auto_a").await.remove(0);
    tokio::time::advance(Duration::from_secs(2)).await;
    let second = runner.run_once(NOW + 120);
    tokio::pin!(second);
    tokio::select! {
        _ = targets.entered.notified() => {}
        result = &mut second => panic!("replacement lease completed: {result:?}"),
    }
    let new = invocations(&store, "auto_a").await.remove(0);
    assert_ne!(old.claimed_by, new.claimed_by);
    first.await.unwrap();
    assert_eq!(
        invocations(&store, "auto_a").await[0].claimed_by,
        new.claimed_by
    );
    targets.resume.notify_one();
    second.await.unwrap();
    assert_eq!(
        invocations(&store, "auto_a").await[0].status,
        InvocationStatus::Completed
    );
}

#[tokio::test(start_paused = true)]
async fn shutdown_and_target_edit_cannot_redirect_an_unconfirmed_delivery() {
    let (store, targets, runner, _root) = setup(1, true).await;
    let shutdown = CancellationToken::new();
    let scheduler_loop = runner.run(shutdown.clone());
    tokio::pin!(scheduler_loop);
    tokio::select! {
        _ = targets.entered.notified() => {}
        result = &mut scheduler_loop => panic!("loop ended before cancellation: {result:?}"),
    }
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(1), scheduler_loop)
        .await
        .unwrap()
        .unwrap();
    let old = invocations(&store, "auto_a").await.remove(0);
    assert_eq!(old.status, InvocationStatus::Queued);
    store
        .update_automation(
            "auto_a",
            AutomationPatch {
                target: Some(existing_target("agent-new")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let replacement = scheduler(
        Arc::new(StubTargets::default()),
        store.clone(),
        _root.path(),
        2,
    );
    replacement
        .run_once(old.lease_expires_at.unwrap())
        .await
        .unwrap();
    let terminal = &invocations(&store, "auto_a").await[0];
    assert_eq!(terminal.status, InvocationStatus::Failed);
    assert_eq!(terminal.error.as_ref().unwrap().code, "target_changed");
    assert_eq!(targets.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        stored(&store, "auto_a").await.status,
        AutomationStatus::Active
    );
}
