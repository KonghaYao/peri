//! Keyed directory: one executor per key, lookups never create by accident.

use super::*;
use crate::actor::service::ActorServiceConfig;
use crate::domain::ErrorCode;
use crate::store::MemorySwarmStore;

fn key(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
}

fn directory() -> (LocalSessionDirectory, Arc<dyn SwarmStore>) {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let factory = SessionFactory::per_activation(
        Arc::clone(&store),
        ActorServiceConfig::cluster_closed(),
        None,
    );
    (
        LocalSessionDirectory::new(factory, Arc::clone(&store)),
        store,
    )
}

#[test]
fn the_same_key_reuses_one_executor() {
    let (directory, _) = directory();
    let first = directory.executor(&key("agent-one"));
    let second = directory.executor(&key("agent-one"));
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(directory.entry_count(), 1);
}

/// Each key owns its own executor, so a key blocked in a store read or ACP
/// cannot hold another key's lookup. The blocked-store proof runs through the
/// public service in `tests/it/swarm_p0_scheduling_test.rs`; here the keys are
/// served concurrently and both settle without waiting for each other.
#[tokio::test]
async fn different_keys_do_not_share_an_executor() {
    let (directory, _) = directory();
    let a = key("agent-a");
    let b = key("agent-b");
    let (first, second) = tokio::join!(directory.get_session(&a), directory.get_session(&b),);
    assert_eq!(
        first.expect_err("no row was seeded").code(),
        ErrorCode::UnknownAgent
    );
    assert_eq!(
        second.expect_err("no row was seeded").code(),
        ErrorCode::UnknownAgent
    );
    assert_eq!(
        directory.entry_count(),
        0,
        "failed reads must not allocate executors"
    );
    assert!(!Arc::ptr_eq(
        &directory.executor(&a),
        &directory.executor(&b)
    ));
    assert_eq!(directory.entry_count(), 2);
}

/// The list overlay is a read: it must not allocate a host for a cold key.
#[tokio::test]
async fn the_overlay_peek_does_not_create_an_entry() {
    let (directory, store) = directory();
    let id = key("agent-cold");

    assert!(directory.live_overlay(&id).await.expect("peek").is_none());
    assert_eq!(directory.entry_count(), 0);
    assert!(store
        .swarm_get_session(id.as_str())
        .await
        .expect("store read")
        .is_none());
}

/// `create_session` subscribes before the row exists, so the stream must
/// register its key without touching the store.
#[tokio::test]
async fn pre_subscribe_creates_the_key_without_a_row() {
    let (directory, store) = directory();
    let id = key("agent-streaming");

    let subscription = directory.open_stream(&id).await.expect("pre-subscribe");
    assert!(subscription.backlog().is_empty());
    assert_eq!(directory.entry_count(), 1);
    assert!(store
        .swarm_get_session(id.as_str())
        .await
        .expect("store read")
        .is_none());
}

/// A command routed to another key's executor is refused; the directory only
/// hands out executors it created for that key.
#[tokio::test]
async fn a_keyed_executor_refuses_another_key() {
    let (directory, _) = directory();
    let executor = directory.executor(&key("agent-keyed"));
    let error = executor
        .get_session(&key("agent-other"))
        .await
        .expect_err("a keyed executor serves one key");
    assert_eq!(error.code(), ErrorCode::InvalidRequest);
}
