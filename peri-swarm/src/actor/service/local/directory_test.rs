//! 目录的代次与关闭语义：同键复用、异键不互相等待、删除后重建新代。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use peri_acp::transport::mpsc::mpsc_transport_pair;
use serde_json::json;

use super::{BeginClose, CloseReason, EntryState, LocalOptions};
use crate::actor::reader::ItemLog;
use crate::actor::runtime::AcpChild;
use crate::actor::service::{
    ActorServiceConfig, LocalSessionDirectory, SessionFactory, SessionRuntime,
};
use crate::domain::{
    ActorKey, EnvironmentKind, EnvironmentRef, ErrorCode, LogicalId, SessionState, SwarmError,
};
use crate::service::{CreateSessionCommand, SessionCommands};
use crate::store::{MemorySwarmStore, SwarmSessionRow, SwarmStore};
use crate::vaults::session::VaultIds;

fn key(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
}

fn directory(options: LocalOptions) -> (Arc<LocalSessionDirectory>, Arc<dyn SwarmStore>) {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let factory =
        SessionFactory::per_activation(Arc::clone(&store), ActorServiceConfig::default(), None);
    (
        Arc::new(LocalSessionDirectory::with_options(
            factory,
            store.clone(),
            options,
        )),
        store,
    )
}

fn row(id: &LogicalId) -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: id.as_str().to_owned(),
        root_session_id: "0192f0c6-0000-7000-8000-0000000000c1".to_owned(),
        actor_key: ActorKey::new(id.clone()).storage_key(),
        cwd: "/tmp".to_owned(),
        state: SessionState::Idle,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: Default::default(),
        environment: EnvironmentRef::none(),
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq: 0,
    }
}

fn assert_unknown(error: &SwarmError) {
    assert_eq!(error.code(), ErrorCode::UnknownAgent, "{error}");
}

#[tokio::test]
async fn the_same_key_reuses_one_generation() {
    let (directory, _) = directory(LocalOptions::default());
    let id = key("agent-reuse");
    for _ in 0..2 {
        assert_unknown(&directory.get_session(&id).await.expect_err("no row"));
    }
    assert_eq!(
        directory.stats().entries,
        0,
        "failed reads must not allocate an executor"
    );
    assert_eq!(directory.entry_for(&id).generation(), 1);
    let stats = directory.stats();
    assert_eq!(stats.entries, 1);
    assert_eq!(stats.live, 1);
    assert_eq!(stats.generations, 1);
}

/// While A's generation is closing, B must still be served: the directory lock
/// is per entry and the closing wait happens on A's own entry.
#[tokio::test]
async fn a_closing_key_does_not_block_another_key() {
    let (directory, _) = directory(LocalOptions {
        retire_wait_budget: Duration::from_millis(150),
        ..LocalOptions::default()
    });
    let a = key("agent-closing-a");
    let b = key("agent-closing-b");
    let entry = directory.entry_for(&a);
    let BeginClose::Started(guard) = entry.begin_closing(CloseReason::Delete) else {
        panic!("a live entry must start closing");
    };
    let waiting = {
        let directory = Arc::clone(&directory);
        let a = a.clone();
        tokio::spawn(async move { directory.get_session(&a).await })
    };
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(entry.observe().2, 1, "A's command is waiting");

    let other = tokio::time::timeout(Duration::from_millis(50), directory.get_session(&b))
        .await
        .expect("B settles while A is closing")
        .expect_err("no row");
    assert_eq!(other.code(), ErrorCode::UnknownAgent);

    let error = waiting.await.expect("waiter join").expect_err("A waits");
    assert_eq!(error.code(), ErrorCode::QueueUnavailable);
    assert_eq!(
        error.details()["reason"],
        json!("generation_closing_timeout")
    );
    assert_eq!(error.details()["retryable"], json!(true));
    guard.reopen();
    assert_eq!(entry.observe().0, EntryState::Live);
    assert_unknown(&directory.get_session(&a).await.expect_err("no row"));
}

#[tokio::test]
async fn a_waiter_is_released_when_the_close_fails() {
    let (directory, _) = directory(LocalOptions::default());
    let id = key("agent-reopen");
    let entry = directory.entry_for(&id);
    let BeginClose::Started(guard) = entry.begin_closing(CloseReason::Delete) else {
        panic!("a live entry must start closing");
    };
    let waiting = {
        let directory = Arc::clone(&directory);
        let id = id.clone();
        tokio::spawn(async move { directory.get_session(&id).await })
    };
    tokio::time::sleep(Duration::from_millis(10)).await;
    guard.reopen();
    let error = waiting
        .await
        .expect("waiter join")
        .expect_err("the row still does not exist");
    assert_eq!(error.code(), ErrorCode::UnknownAgent);
}

#[tokio::test]
async fn a_failed_delete_reopens_the_generation() {
    let (directory, _) = directory(LocalOptions::default());
    let id = key("agent-missing");
    let error = directory
        .delete_session(&id)
        .await
        .expect_err("there is no row to delete");
    assert_eq!(error.code(), ErrorCode::UnknownAgent);
    let stats = directory.stats();
    assert_eq!(stats.entries, 1, "the failed generation stays addressable");
    assert_eq!(stats.live, 1);
    assert_eq!(stats.generations, 1);
}

#[tokio::test]
async fn delete_then_recreate_uses_a_new_generation() {
    let (directory, store) = directory(LocalOptions::default());
    let id = key("agent-recreate");
    store
        .swarm_upsert_session(row(&id))
        .await
        .expect("seed the session");
    let first = directory.entry_for(&id);
    directory.delete_session(&id).await.expect("delete");
    assert_eq!(
        directory.stats().entries,
        0,
        "a deleted key leaves no entry"
    );
    assert_eq!(first.observe().0, EntryState::Removed);
    assert_unknown(&directory.get_session(&id).await.expect_err("deleted"));
    assert_eq!(
        directory.stats().entries,
        0,
        "a failed read after delete must not allocate the successor"
    );
    let _successor = directory.entry_for(&id);

    let stats = directory.stats();
    assert_eq!(stats.generations, 2, "the rebuild is a new generation");
    assert_eq!(stats.entries, 1);
    assert_eq!(stats.live, 1);
    assert_eq!(stats.retiring, 0);
    assert_eq!(directory.entry_for(&id).generation(), 2);

    // A late completion of the old generation must not remove its successor.
    assert!(!directory.remove_if_current(&id, &first));
    assert_eq!(directory.stats().entries, 1);
    assert_eq!(directory.entry_for(&id).generation(), 2);
    assert_eq!(first.observe().0, EntryState::Removed);
}

fn create_command(id: &LogicalId) -> CreateSessionCommand {
    CreateSessionCommand {
        logical_id: id.clone(),
        cwd: PathBuf::from("/tmp"),
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        metadata: Default::default(),
        prompt_cache_options: Default::default(),
        initial_input: None,
        initial_input_id: None,
        saved_agent: None,
        environment: EnvironmentKind::None,
        environment_id: None,
        vault_ids: VaultIds::default(),
        vault_allowed_domains: None,
        root_session_id: None,
        defer_initial_turn: false,
    }
}

/// A delete whose stop is not confirmed keeps this exact generation: a rebuild
/// must observe 502 instead of publishing a second executor.
#[tokio::test]
async fn an_unconfirmed_delete_keeps_the_generation_and_blocks_a_rebuild() {
    let (directory, store) = directory(LocalOptions::default());
    let id = key("agent-delete-unconfirmed");
    store
        .swarm_upsert_session(row(&id))
        .await
        .expect("seed the session");
    let entry = directory.entry_for(&id);
    let executor = entry.executor();
    let hub = executor.hub_for(id.as_str());
    let log = Arc::new(ItemLog::new(
        id.as_str(),
        Arc::clone(&store),
        hub.sender(),
        hub.tail(),
    ));
    let (client, _server) = mpsc_transport_pair();
    let child = AcpChild::for_test_unconfirmed(Arc::new(client), "sess-delete-unconfirmed");
    executor.publish_runtime(Arc::new(SessionRuntime::new(Arc::new(child), log)));

    let error = directory
        .delete_session(&id)
        .await
        .expect_err("the stop must be unconfirmed");
    assert_eq!(error.code(), ErrorCode::UpstreamUnavailable);
    assert_eq!(
        error.details()["operation"],
        json!("local_stop_unconfirmed")
    );

    let stats = directory.stats();
    assert_eq!(stats.entries, 1, "the generation stays addressable");
    assert_eq!(stats.stop_unconfirmed, 1);
    assert_eq!(stats.generations, 1, "no successor was allocated");
    assert!(
        Arc::ptr_eq(&entry, &directory.entry_for(&id)),
        "the same executor must own the key"
    );

    // A read after the failed delete is refused before it can start a host.
    let error = directory.get_session(&id).await.expect_err("blocked");
    assert_eq!(error.code(), ErrorCode::UpstreamUnavailable);
    assert_eq!(
        error.details()["operation"],
        json!("local_stop_unconfirmed")
    );

    // The same is true for a rebuild: no second executor, no new generation.
    let error = directory
        .create_session(create_command(&id))
        .await
        .expect_err("blocked");
    assert_eq!(error.code(), ErrorCode::UpstreamUnavailable);
    assert_eq!(
        error.details()["operation"],
        json!("local_stop_unconfirmed")
    );
    assert_eq!(directory.stats().generations, 1);
    assert_eq!(directory.stats().entries, 1);
}
