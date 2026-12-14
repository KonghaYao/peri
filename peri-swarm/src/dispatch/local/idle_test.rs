//! 空闲退役调度器（P4 slice D）：到期、旧代、阻断与 drain。
//!
//! 这些用例使用 `tokio::time::pause`：没有真实 ACP 宿主，到期复核与关闭
//! 路径只读内存 store，因此受控时间足够稳定。带真实宿主的集成用例在
//! `tests/it/swarm_p4_idle_test.rs`，那里只能使用短的真实空闲。
//!
//! ```sh
//! ./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib -- idle
//! ```

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::LocalSessionDirectory;
use super::{CommandClass, EntryState, LocalOptions};
use crate::actor::service::{ActorServiceConfig, SessionFactory};
use crate::dispatch::SessionCommands;
use crate::domain::{
    ActorKey, EnvironmentRef, ErrorCode, ItemOrder, ItemsWindow, LogicalId, SessionState,
};
use crate::store::{MemorySwarmStore, SwarmSessionRow, SwarmStore};

fn key(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
}

fn idle_directory(
    idle_after: Duration,
    retry: Duration,
) -> (Arc<LocalSessionDirectory>, Arc<dyn SwarmStore>) {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let factory = SessionFactory::per_activation(
        Arc::clone(&store),
        ActorServiceConfig::cluster_closed(),
        None,
    );
    let options = LocalOptions {
        idle_after: Some(idle_after),
        idle_retry: retry,
        retire_grace: Duration::from_secs(1),
        ..LocalOptions::default()
    };
    (
        LocalSessionDirectory::with_idle(factory, Arc::clone(&store), options),
        store,
    )
}

fn row(id: &LogicalId) -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: id.as_str().to_owned(),
        root_session_id: "0192f0c6-0000-7000-8000-0000000000d1".to_owned(),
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

fn scheduler(directory: &LocalSessionDirectory) -> Arc<super::IdleScheduler> {
    Arc::clone(directory.idle_scheduler().expect("idle scheduler"))
}

#[tokio::test(start_paused = true)]
async fn a_due_deadline_retires_the_generation() {
    let (directory, _) = idle_directory(Duration::from_secs(300), Duration::from_millis(50));
    let id = key("agent-idle-due");
    let entry = directory.entry_for(&id);
    let scheduler = scheduler(&directory);
    assert_eq!(directory.stats().entries, 1);
    assert_eq!(directory.stats().armed_deadlines, 1);

    tokio::time::advance(Duration::from_secs(299)).await;
    scheduler.sweep_once(tokio::time::Instant::now()).await;
    assert_eq!(entry.observe().0, EntryState::Live);
    assert_eq!(directory.stats().live, 1, "not due yet");

    tokio::time::advance(Duration::from_secs(1)).await;
    scheduler.sweep_once(tokio::time::Instant::now()).await;
    assert_eq!(entry.observe().0, EntryState::Removed);
    let stats = directory.stats();
    assert_eq!(stats.entries, 0);
    assert_eq!(stats.live, 0);
    assert_eq!(stats.armed_deadlines, 0, "a retired key leaves no deadline");
}

/// A read (and list) must not extend the deadline: only Work/Control renew.
#[tokio::test(start_paused = true)]
async fn a_read_does_not_renew_the_idle_deadline() {
    let (directory, _) = idle_directory(Duration::from_secs(300), Duration::from_millis(50));
    let id = key("agent-idle-read");
    directory.entry_for(&id);

    tokio::time::advance(Duration::from_secs(200)).await;
    // The row is absent: the read and the list fail after taking (and
    // releasing) a `Read` lease. A renewal here would push the deadline past
    // the assertions below.
    let error = directory.get_session(&id).await.expect_err("no row");
    assert_eq!(error.code(), ErrorCode::UnknownAgent);
    let _ = directory
        .list_items(
            &id,
            ItemsWindow {
                order: ItemOrder::Asc,
                after: None,
                after_id: None,
                limit: 10,
            },
        )
        .await;

    tokio::time::advance(Duration::from_secs(100)).await;
    scheduler(&directory)
        .sweep_once(tokio::time::Instant::now())
        .await;
    assert_eq!(
        directory.stats().entries,
        0,
        "the original 300s deadline still applied"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stale_deadline_cannot_replace_the_successor() {
    let (directory, store) = idle_directory(Duration::from_secs(300), Duration::from_millis(50));
    let id = key("agent-idle-successor");
    store
        .swarm_upsert_session(row(&id))
        .await
        .expect("seed the session");
    let first = directory.entry_for(&id);
    directory.delete_session(&id).await.expect("delete");

    let second = directory.entry_for(&id);
    assert_eq!(second.generation(), 2);
    assert_eq!(second.observe().0, EntryState::Live);

    // A late renewal for the removed generation is merged into the successor's
    // single slot instead of queuing another deadline. It must not retire the
    // successor, and it must not displace the successor's own timer either.
    let scheduler = scheduler(&directory);
    let before_successor = tokio::time::Instant::now()
        .checked_sub(Duration::from_secs(299))
        .expect("paused clock");
    scheduler.arm(id.as_str(), first.generation(), before_successor);
    assert_eq!(
        directory.stats().armed_deadlines,
        1,
        "the old generation leaves no second deadline"
    );
    tokio::time::advance(Duration::from_secs(2)).await;
    scheduler.sweep_once(tokio::time::Instant::now()).await;

    assert_eq!(second.observe().0, EntryState::Live);
    assert_eq!(directory.stats().entries, 1);
    assert_eq!(directory.stats().live, 1);
    assert_eq!(directory.entry_for(&id).generation(), 2);

    // The successor kept its own deadline and still retires on it.
    tokio::time::advance(Duration::from_secs(299)).await;
    scheduler.sweep_once(tokio::time::Instant::now()).await;
    assert_eq!(directory.stats().entries, 0, "the successor was retired");
}

/// Renewal replaces the key's deadline instead of appending one: a hot key that
/// renews on every activity keeps exactly one pending deadline.
#[tokio::test(start_paused = true)]
async fn repeated_renewals_keep_one_pending_deadline_per_key() {
    let (directory, _) = idle_directory(Duration::from_secs(300), Duration::from_millis(50));
    let id = key("agent-idle-hot");
    let entry = directory.entry_for(&id);

    for round in 0..10 {
        tokio::time::advance(Duration::from_secs(60)).await;
        let lease = entry
            .acquire(CommandClass::Work, Duration::from_millis(10))
            .await
            .expect("work lease");
        drop(lease);
        assert_eq!(
            directory.stats().armed_deadlines,
            1,
            "round {round}: one key keeps one deadline"
        );

        // The renewal moved the deadline past the current instant.
        scheduler(&directory)
            .sweep_once(tokio::time::Instant::now())
            .await;
        assert_eq!(entry.observe().0, EntryState::Live, "round {round}");
    }

    // No new work: the last renewal expires and the generation retires.
    tokio::time::advance(Duration::from_secs(300)).await;
    scheduler(&directory)
        .sweep_once(tokio::time::Instant::now())
        .await;
    assert_eq!(entry.observe().0, EntryState::Removed);
    assert_eq!(directory.stats().armed_deadlines, 0);
}

#[tokio::test(start_paused = true)]
async fn an_activity_lease_blocks_retirement_until_it_is_released() {
    let (directory, _) = idle_directory(Duration::from_secs(300), Duration::from_millis(50));
    let id = key("agent-idle-activity");
    let entry = directory.entry_for(&id);
    let proof = entry
        .executor()
        .open_stream(&id)
        .await
        .expect("pre-subscribe");

    tokio::time::advance(Duration::from_secs(300)).await;
    scheduler(&directory)
        .sweep_once(tokio::time::Instant::now())
        .await;
    assert_eq!(entry.observe().0, EntryState::Live);
    assert_eq!(directory.stats().live, 1, "the host was not closed");
    assert_eq!(directory.stats().armed_deadlines, 1, "re-armed for retry");

    drop(proof);
    tokio::time::advance(Duration::from_secs(300)).await;
    scheduler(&directory)
        .sweep_once(tokio::time::Instant::now())
        .await;
    assert_eq!(entry.observe().0, EntryState::Removed);
    assert_eq!(directory.stats().entries, 0);
}

#[tokio::test(start_paused = true)]
async fn a_queued_turn_blocks_retirement() {
    let (directory, store) = idle_directory(Duration::from_secs(300), Duration::from_millis(50));
    let id = key("agent-idle-queued");
    store
        .swarm_upsert_session(row(&id))
        .await
        .expect("seed the session");
    let entry = directory.entry_for(&id);
    let log = entry.executor().install_test_host(&id, true);
    log.begin_turn("req-queued", "turn-queued")
        .await
        .expect("turn opens");

    tokio::time::advance(Duration::from_secs(300)).await;
    scheduler(&directory)
        .sweep_once(tokio::time::Instant::now())
        .await;
    assert_eq!(entry.observe().0, EntryState::Live, "an open turn blocks");
    assert!(log.has_open_turn());
    assert_eq!(directory.stats().entries, 1);
}

#[tokio::test(start_paused = true)]
async fn an_unconfirmed_stop_keeps_the_entry_and_stops_the_timer() {
    let (directory, _) = idle_directory(Duration::from_secs(300), Duration::from_millis(50));
    let id = key("agent-idle-unconfirmed");
    let entry = directory.entry_for(&id);
    entry.executor().install_test_host(&id, false);

    tokio::time::advance(Duration::from_secs(300)).await;
    scheduler(&directory)
        .sweep_once(tokio::time::Instant::now())
        .await;

    let (state, _, _) = entry.observe();
    assert!(
        matches!(state, EntryState::StopUnconfirmed { .. }),
        "unexpected state: {state:?}"
    );
    let stats = directory.stats();
    assert_eq!(stats.entries, 1, "the generation stays addressable");
    assert_eq!(stats.stop_unconfirmed, 1);
    assert_eq!(stats.armed_deadlines, 0, "an unconfirmed stop is final");
    assert_eq!(stats.generations, 1, "no successor was allocated");

    // A re-access reports the shared 502 instead of publishing an executor.
    let error = directory.get_session(&id).await.expect_err("blocked");
    assert_eq!(error.code(), ErrorCode::UpstreamUnavailable);
    assert_eq!(
        error.details()["operation"],
        json!("local_stop_unconfirmed")
    );
}

#[tokio::test(start_paused = true)]
async fn drain_clears_the_heap_without_retiring() {
    let (directory, _) = idle_directory(Duration::from_secs(300), Duration::from_millis(50));
    for name in ["agent-drain-a", "agent-drain-b", "agent-drain-c"] {
        directory.entry_for(&key(name));
    }
    let scheduler = scheduler(&directory);
    assert_eq!(directory.stats().armed_deadlines, 3);

    scheduler.drain(Duration::from_secs(1)).await;
    assert_eq!(directory.armed_deadlines(), 0, "the heap is empty");
    assert_eq!(directory.stats().live, 3, "drain does not close hosts");

    // A stopped scheduler refuses later renewals; a process close owns the rest.
    scheduler.arm("agent-drain-a", 1, tokio::time::Instant::now());
    assert_eq!(directory.armed_deadlines(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_idle_retirement_does_not_touch_the_session_row() {
    let (directory, store) = idle_directory(Duration::from_secs(300), Duration::from_millis(50));
    let id = key("agent-idle-row");
    store
        .swarm_upsert_session(row(&id))
        .await
        .expect("seed the session");
    let before = store
        .swarm_get_session(id.as_str())
        .await
        .expect("row")
        .expect("seeded");
    directory.entry_for(&id);

    tokio::time::advance(Duration::from_secs(300)).await;
    scheduler(&directory)
        .sweep_once(tokio::time::Instant::now())
        .await;
    assert_eq!(directory.stats().entries, 0);

    let after = store
        .swarm_get_session(id.as_str())
        .await
        .expect("row")
        .expect("still there");
    assert_eq!(after.state, before.state);
    assert_eq!(after.last_activity_at, before.last_activity_at);
    assert_eq!(after.root_session_id, before.root_session_id);
}

/// Delete keeps its own reason; the idle scheduler never owns delete state.
#[tokio::test(start_paused = true)]
async fn a_delete_after_the_idle_timer_leaves_a_new_generation() {
    let (directory, store) = idle_directory(Duration::from_secs(300), Duration::from_millis(50));
    let id = key("agent-idle-delete");
    store
        .swarm_upsert_session(row(&id))
        .await
        .expect("seed the session");
    directory.entry_for(&id);
    tokio::time::advance(Duration::from_secs(300)).await;
    scheduler(&directory)
        .sweep_once(tokio::time::Instant::now())
        .await;
    assert_eq!(directory.stats().entries, 0);

    // The row still exists after an idle retirement: delete works without a host.
    directory.delete_session(&id).await.expect("delete");
    assert_eq!(directory.stats().entries, 0);
}

#[tokio::test(start_paused = true)]
async fn deletion_releases_a_long_deadline_immediately() {
    let (directory, store) = idle_directory(Duration::from_secs(86_400), Duration::from_secs(1));
    for i in 0..32 {
        let id = key(&format!("agent-deadline-{i}"));
        store.swarm_upsert_session(row(&id)).await.unwrap();
        directory.entry_for(&id);
        assert_eq!(directory.armed_deadlines(), 1);
        directory.delete_session(&id).await.unwrap();
        assert_eq!(directory.armed_deadlines(), 0);
        assert_eq!(directory.stats().entries, 0);
    }
}

#[tokio::test(start_paused = true)]
async fn shutdown_retries_a_retained_child_and_never_turns_missing_proof_into_success() {
    let (directory, _) = idle_directory(Duration::from_secs(1), Duration::from_secs(1));
    let id = key("agent-exit-unconfirmed");
    let entry = directory.entry_for(&id);
    entry.executor().install_test_host(&id, false);
    tokio::time::advance(Duration::from_secs(1)).await;
    scheduler(&directory)
        .sweep_once(tokio::time::Instant::now())
        .await;
    assert_eq!(directory.stats().stop_unconfirmed, 1);
    for _ in 0..2 {
        let reports = directory
            .shutdown_all_and_settle(Duration::from_secs(1))
            .await;
        assert_eq!(reports.len(), 1);
        assert!(!reports[0].complete);
        assert_eq!(reports[0].session_id, "sess-unconfirmed");
        assert!(entry.executor().owns_shutdown_handle());
        assert_eq!(directory.stats().stop_unconfirmed, 1);
    }
}

#[tokio::test(start_paused = true)]
async fn process_exit_ends_pre_subscriptions_even_if_an_executor_reference_survives() {
    let (directory, _) = idle_directory(Duration::from_secs(1), Duration::from_secs(1));
    let id = key("agent-stream-exit");
    let (_, mut stream) = directory.open_stream(&id).await.unwrap().into_parts();
    let executor = directory.executor(&id);
    directory
        .shutdown_all_and_settle(Duration::from_secs(1))
        .await;
    assert!(executor.is_retired());
    assert_eq!(
        stream.end_reason(),
        Some(crate::domain::GapReason::HostGone)
    );
    assert!(matches!(
        stream.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Closed)
    ));
}
