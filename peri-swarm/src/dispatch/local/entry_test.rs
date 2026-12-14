//! `KeyEntry` 状态机：关闭入口、等待、租约与续期。

use std::sync::Arc;
use std::time::Duration;

use super::{AcquireOutcome, BeginClose, CloseReason, CommandClass, EntryState, KeyEntry};
use crate::actor::service::{AcpSwarmService, ActorServiceConfig};
use crate::store::MemorySwarmStore;

fn entry() -> Arc<KeyEntry> {
    let executor = Arc::new(AcpSwarmService::new(
        Arc::new(MemorySwarmStore::new()),
        ActorServiceConfig::cluster_closed(),
    ));
    Arc::new(KeyEntry::new(1, executor))
}

#[tokio::test]
async fn a_live_entry_hands_out_one_lease_per_command() {
    let entry = entry();
    let first = entry
        .acquire(CommandClass::Work, Duration::from_millis(50))
        .await
        .expect("live entry");
    let second = entry
        .acquire(CommandClass::Read, Duration::from_millis(50))
        .await
        .expect("live entry");
    assert_eq!(first.generation(), 1);
    assert_eq!(entry.observe().0, EntryState::Live);
    assert_eq!(entry.observe().1, 2, "both leases are held");
    drop(first);
    drop(second);
    assert_eq!(entry.observe().1, 0);
}

#[tokio::test]
async fn a_closing_entry_times_out_without_reopening_itself() {
    let entry = entry();
    let BeginClose::Started(guard) = entry.begin_closing(CloseReason::Delete) else {
        panic!("a live entry must start closing");
    };
    let started = tokio::time::Instant::now();
    let outcome = entry
        .acquire(CommandClass::Work, Duration::from_millis(40))
        .await;
    assert!(matches!(outcome, Err(AcquireOutcome::Closing { .. })));
    assert!(started.elapsed() >= Duration::from_millis(30));
    assert_eq!(entry.observe().2, 0, "the waiter count is returned");
    assert!(matches!(entry.observe().0, EntryState::Closing { .. }));
    // A failed close puts the entry back; the next command is admitted.
    guard.reopen();
    assert_eq!(entry.observe().0, EntryState::Live);
    assert!(entry
        .acquire(CommandClass::Work, Duration::from_millis(10))
        .await
        .is_ok());
}

#[tokio::test]
async fn dropping_a_close_guard_reopens_the_entry() {
    let entry = entry();
    let BeginClose::Started(guard) = entry.begin_closing(CloseReason::Delete) else {
        panic!("a live entry must start closing");
    };
    drop(guard);
    assert_eq!(entry.observe().0, EntryState::Live);
    assert!(entry
        .try_acquire(CommandClass::Read)
        .is_some_and(|lease| lease.generation() == 1));
}

#[tokio::test]
async fn a_removed_entry_is_not_handed_out() {
    let entry = entry();
    let BeginClose::Started(guard) = entry.begin_closing(CloseReason::Delete) else {
        panic!("a live entry must start closing");
    };
    assert!(entry.try_acquire(CommandClass::Read).is_none());
    guard.removed();
    assert_eq!(entry.observe().0, EntryState::Removed);
    assert!(matches!(
        entry
            .acquire(CommandClass::Read, Duration::from_millis(10))
            .await,
        Err(AcquireOutcome::Removed)
    ));
}

#[tokio::test]
async fn a_waiter_wakes_when_the_generation_closes() {
    let entry = entry();
    let BeginClose::Started(guard) = entry.begin_closing(CloseReason::Delete) else {
        panic!("a live entry must start closing");
    };
    let waiting = {
        let entry = Arc::clone(&entry);
        tokio::spawn(async move {
            entry
                .acquire(CommandClass::Read, Duration::from_secs(2))
                .await
        })
    };
    // Let the waiter park, then confirm it observes the removal.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(entry.observe().2, 1, "the command is waiting");
    guard.removed();
    let outcome = waiting.await.expect("waiter join");
    assert!(matches!(outcome, Err(AcquireOutcome::Removed)));
    assert_eq!(entry.observe().2, 0);
}

#[tokio::test]
async fn only_work_and_control_leases_renew_the_idle_anchor() {
    let entry = entry();
    let before = entry.last_active();
    tokio::time::sleep(Duration::from_millis(5)).await;
    let read = entry.try_acquire(CommandClass::Read).expect("read lease");
    drop(read);
    assert_eq!(entry.last_active(), before, "reads do not renew");
    let work = entry.try_acquire(CommandClass::Work).expect("work lease");
    drop(work);
    assert!(entry.last_active() > before, "work renews");
}

/// A closing generation refuses to publish hosts: an init task still queued on
/// the structure lock must not attach the successor's session after the delete.
#[tokio::test]
async fn closing_a_generation_retires_its_executor() {
    let entry = entry();
    assert!(!entry.executor().is_retired());
    let BeginClose::Started(guard) = entry.begin_closing(CloseReason::Delete) else {
        panic!("a live entry must start closing");
    };
    assert!(entry.executor().is_retired());
    guard.reopen();
    assert!(!entry.executor().is_retired());
}

#[tokio::test(start_paused = true)]
async fn cancelled_commands_leave_no_waiter_and_interrupted_stops_keep_the_fence() {
    let entry = entry();
    let BeginClose::Started(mut guard) = entry.begin_closing(CloseReason::Delete) else {
        panic!("a live generation can close");
    };
    let mut waiting = Box::pin(entry.acquire(CommandClass::Read, Duration::from_secs(5)));
    assert!(futures::poll!(&mut waiting).is_pending());
    assert_eq!(entry.observe().2, 1);
    drop(waiting);
    assert_eq!(entry.observe().2, 0);
    guard.require_proof();
    drop(guard);
    assert!(matches!(
        entry.observe().0,
        EntryState::StopUnconfirmed { .. }
    ));
    assert!(entry.executor().is_retired());
    assert!(entry.try_acquire(CommandClass::Work).is_none());
}
