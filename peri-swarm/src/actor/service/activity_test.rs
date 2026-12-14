//! 活动凭证：分类计数、释放通知、订阅生命周期与退役 hook。

use std::sync::Arc;
use std::time::Duration;

use super::activity::{ActivityKind, ActivityLedger};
use super::*;
use crate::domain::LogicalId;
use crate::service::SessionCommands;
use crate::store::MemorySwarmStore;

fn logical_id() -> LogicalId {
    LogicalId::parse("agent-activity-test").expect("logical id")
}

#[tokio::test]
async fn each_category_is_counted_and_released() {
    let ledger = ActivityLedger::new();
    for kind in ActivityKind::ALL {
        let lease = ledger.acquire(kind);
        assert_eq!(ledger.count(kind), 1, "{kind:?}");
        assert_eq!(ledger.total(), 1, "{kind:?}");
        drop(lease);
        assert_eq!(ledger.count(kind), 0, "{kind:?}");
    }
    assert_eq!(ledger.total(), 0);
}

#[tokio::test]
async fn concurrent_leases_in_one_category_are_counted_separately() {
    let ledger = ActivityLedger::new();
    let first = ledger.acquire(ActivityKind::Turn);
    let second = ledger.acquire(ActivityKind::Turn);
    assert_eq!(ledger.count(ActivityKind::Turn), 2);
    drop(first);
    assert_eq!(ledger.count(ActivityKind::Turn), 1);
    drop(second);
    assert_eq!(ledger.count(ActivityKind::Turn), 0);
}

#[tokio::test]
async fn a_released_lease_notifies_waiters_and_runs_the_hook() {
    let ledger = ActivityLedger::new();
    let touched = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hook = {
        let touched = Arc::clone(&touched);
        Arc::new(move || {
            touched.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })
    };
    ledger.set_release_hook(hook);

    let lease = ledger.acquire(ActivityKind::Turn);
    let waiter = {
        let ledger = Arc::clone(&ledger);
        tokio::spawn(async move { ledger.released().notified().await })
    };
    // Let the waiter register before the release.
    tokio::time::sleep(Duration::from_millis(20)).await;
    drop(lease);
    tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .expect("the release wakes the waiter")
        .expect("waiter join");
    assert_eq!(touched.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(ledger.total(), 0);
}

/// The stream owns one subscription proof; dropping the returned subscription
/// must return both the budget and the activity count to zero.
#[tokio::test]
async fn a_subscription_lease_ends_with_the_stream() {
    let store: Arc<_> = Arc::new(MemorySwarmStore::new());
    let service = AcpSwarmService::new(store, ActorServiceConfig::cluster_closed());
    let id = logical_id();
    let stream = service.open_stream(&id).await.expect("pre-subscribe");

    assert_eq!(service.subscription_receiver_count(id.as_str()), 1);
    assert_eq!(service.activity().count(ActivityKind::Subscription), 1);
    assert_eq!(service.activity().total(), 1);

    drop(stream);
    assert_eq!(service.subscription_receiver_count(id.as_str()), 0);
    assert_eq!(service.activity().count(ActivityKind::Subscription), 0);
    assert_eq!(service.activity().total(), 0);
}

/// A commit/turn proof is released by the task itself, never by the caller's
/// future; this is the property the sleep decision relies on.
#[tokio::test]
async fn a_turn_lease_is_released_when_its_task_ends() {
    let ledger = ActivityLedger::new();
    let task = {
        let ledger = Arc::clone(&ledger);
        tokio::spawn(async move {
            let _lease = ledger.acquire(ActivityKind::Turn);
            tokio::time::sleep(Duration::from_millis(10)).await;
        })
    };
    tokio::time::sleep(Duration::from_millis(2)).await;
    task.await.expect("task");
    assert_eq!(ledger.count(ActivityKind::Turn), 0);
}
