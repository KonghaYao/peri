//! 有界准入：唯一键洪峰、FIFO、等待者放弃、控制命令旁路。
//!
//! 直接驱动准入池，控制排队、释放和轮询顺序。通过目录与执行者入口检查
//! 过载拒绝、控制命令旁路、初始化取消和名额释放。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use tokio::sync::{oneshot, Notify};

use super::LocalSessionDirectory;
use super::{LocalAdmission, LocalOptions};
use crate::actor::service::{ActorServiceConfig, SessionFactory};
use crate::domain::{
    ActorKey, EnvironmentKind, EnvironmentRef, ErrorCode, InputKind, InputMode, InputState,
    InputSubmission, ItemOrder, LogicalId, SessionState, SessionsWindow, TurnStatus, TurnsWindow,
};
use crate::service::{CreateSessionCommand, SessionCommands};
use crate::store::{
    InputPut, MemorySwarmStore, StoreError, SwarmBindingRow, SwarmInputRow, SwarmItemPage,
    SwarmItemRow, SwarmSessionPatch, SwarmSessionRow, SwarmSessionUpdate, SwarmStore, SwarmTurnRow,
    SwarmTurnUsageRow, VaultStore,
};
use crate::vaults::VaultError;

fn key(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("logical id")
}

fn admission(capacity: usize, max_waiters: usize, wait_ms: u64) -> Arc<LocalAdmission> {
    LocalAdmission::new(capacity, max_waiters, Duration::from_millis(wait_ms))
}

async fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..2_000 {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Acquire in a task and hand the permit back so the test owns its lifetime.
async fn grant_task(
    admission: Arc<LocalAdmission>,
    key: &'static str,
    granted: oneshot::Sender<super::admission::AdmissionPermit>,
) {
    let permit = admission.acquire(key).await.expect("admitted");
    let _ = granted.send(permit);
}

#[tokio::test(start_paused = true)]
async fn queued_same_key_can_join_after_waking_before_the_head() {
    let pool = admission(1, 1, 5_000);
    let held = pool.acquire("other").await.expect("occupy the only slot");
    let head = pool.acquire("same");
    let follower = pool.acquire("same");
    tokio::pin!(head, follower);
    assert!(futures::poll!(&mut head).is_pending());
    assert!(futures::poll!(&mut follower).is_pending());
    assert_eq!(pool.stats(), (1, 1), "one queue position for both callers");
    drop(held);
    // A grant reserves the entire key. Poll the follower first and leave the
    // head unpolled until its sibling has acquired a share of the same slot.
    let joined = tokio::time::timeout(Duration::from_secs(1), follower)
        .await
        .expect("follower must not depend on polling the head")
        .expect("same key admitted");
    let leader = head.await.expect("head admitted");
    assert_eq!(pool.stats(), (1, 0));
    drop(leader);
    assert_eq!(pool.stats(), (1, 0));
    drop(joined);
    assert_eq!(pool.stats(), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn a_joiner_does_not_pin_the_slot_after_shared_initialization_finishes() {
    let (directory, _) = directory(LocalOptions {
        max_initializing: 1,
        max_init_waiters: 0,
        ..LocalOptions::default()
    });
    let id = key("agent-joined");
    let executor = directory.executor(&id);
    let leader = executor.ensure_live(&id);
    let joiner = executor.ensure_live(&id);
    tokio::pin!(leader, joiner);
    // Enter both calls before the spawned initialization gets its first poll.
    assert!(futures::poll!(&mut leader).is_pending());
    assert!(futures::poll!(&mut joiner).is_pending());
    assert_eq!(directory.admission().stats(), (1, 0));
    assert!(!leader.await.expect("no stored session"));
    // A parked HTTP caller may not poll its result for an arbitrary time.
    assert_eq!(directory.admission().stats(), (0, 0));
    let other = directory.admission().acquire("other").await.unwrap();
    assert!(!joiner.await.expect("same initialization result"));
    assert_eq!(directory.admission().stats(), (1, 0));
    drop(other);
    assert_eq!(directory.admission().stats(), (0, 0));
}

#[tokio::test]
async fn a_unique_key_burst_is_bounded_and_saturates() {
    let admission = admission(2, 2, 5_000);
    let first = admission.acquire("key-a").await.expect("first");
    let second = admission.acquire("key-b").await.expect("second");
    assert_eq!(admission.stats(), (2, 0));

    let (sender_c, receiver_c) = oneshot::channel();
    let (sender_d, mut receiver_d) = oneshot::channel();
    let third = tokio::spawn(grant_task(Arc::clone(&admission), "key-c", sender_c));
    // Enqueue in a known order: the FIFO assertion below depends on it.
    wait_until("the third key queued", || admission.stats() == (2, 1)).await;
    let fourth = tokio::spawn(grant_task(Arc::clone(&admission), "key-d", sender_d));
    wait_until("two queued keys", || admission.stats() == (2, 2)).await;

    let error = admission
        .acquire("key-e")
        .await
        .expect_err("the fifth key is refused");
    assert_eq!(error.code(), ErrorCode::QueueUnavailable);
    assert_eq!(
        error.details()["operation"],
        json!("local_attach_admission")
    );
    assert_eq!(
        error.details()["reason"],
        json!("local_admission_saturated")
    );
    assert_eq!(error.details()["retryable"], json!(true));
    assert_eq!(error.details()["maxInitializing"], json!(2));
    assert_eq!(admission.stats(), (2, 2), "a refused key leaves no trace");

    // FIFO: the third key is admitted first, and the fourth only after a
    // second slot frees.
    drop(first);
    let third_permit = tokio::time::timeout(Duration::from_secs(1), receiver_c)
        .await
        .expect("the head waiter is woken")
        .expect("third permit");
    assert!(
        receiver_d.try_recv().is_err(),
        "the tail waiter still waits"
    );
    assert_eq!(admission.stats(), (2, 1));

    drop(second);
    let fourth_permit = tokio::time::timeout(Duration::from_secs(1), receiver_d)
        .await
        .expect("the tail waiter is woken")
        .expect("fourth permit");
    assert_eq!(admission.stats(), (2, 0));

    drop(third_permit);
    drop(fourth_permit);
    third.await.expect("third task");
    fourth.await.expect("fourth task");
    assert_eq!(admission.stats(), (0, 0));
}

#[tokio::test]
async fn a_waiter_that_leaves_frees_its_queue_slot() {
    let admission = admission(1, 1, 5_000);
    let held = admission.acquire("key-a").await.expect("held");
    let waiter = tokio::spawn({
        let admission = Arc::clone(&admission);
        async move { admission.acquire("key-b").await }
    });
    wait_until("the waiter queued", || admission.stats() == (1, 1)).await;

    waiter.abort();
    let _ = waiter.await;
    wait_until("the abandoned slot was released", || {
        admission.stats() == (1, 0)
    })
    .await;

    // The freed queue slot accepts a replacement instead of reporting
    // saturation; the replacement is admitted by FIFO once the slot frees.
    let (sender, receiver) = oneshot::channel();
    let replacement = tokio::spawn(grant_task(Arc::clone(&admission), "key-c", sender));
    wait_until("the replacement queued", || admission.stats() == (1, 1)).await;
    drop(held);
    let permit = tokio::time::timeout(Duration::from_secs(1), receiver)
        .await
        .expect("the replacement is woken")
        .expect("replacement permit");
    drop(permit);
    replacement.await.expect("replacement task");
    assert_eq!(admission.stats(), (0, 0));
}

#[tokio::test]
async fn an_admission_wait_times_out_with_a_reason() {
    let admission = admission(1, 4, 40);
    let held = admission.acquire("key-a").await.expect("held");
    let error = admission
        .acquire("key-b")
        .await
        .expect_err("the wait budget expires");
    assert_eq!(error.code(), ErrorCode::QueueUnavailable);
    assert_eq!(
        error.details()["operation"],
        json!("local_attach_admission")
    );
    assert_eq!(error.details()["reason"], json!("local_admission_timeout"));
    assert_eq!(error.details()["retryable"], json!(true));
    assert_eq!(admission.stats(), (1, 0), "a timeout leaves no queue entry");

    drop(held);
    let permit = admission.acquire("key-b").await.expect("retry admitted");
    drop(permit);
    assert_eq!(admission.stats(), (0, 0));
}

#[tokio::test]
async fn concurrent_commands_of_one_key_share_a_slot() {
    let admission = admission(1, 0, 1_000);
    let first = admission.acquire("key-a").await.expect("first");
    let second = admission.acquire("key-a").await.expect("shared");
    assert_eq!(admission.stats(), (1, 0), "one key, one slot");

    let error = admission
        .acquire("key-b")
        .await
        .expect_err("another key is refused");
    assert_eq!(
        error.details()["reason"],
        json!("local_admission_saturated")
    );

    drop(first);
    assert_eq!(
        admission.stats(),
        (1, 0),
        "the key keeps its slot while one command still holds it"
    );
    drop(second);
    assert_eq!(admission.stats(), (0, 0));
    let other = admission.acquire("key-b").await.expect("freed");
    drop(other);
}

fn directory(options: LocalOptions) -> (Arc<LocalSessionDirectory>, Arc<dyn SwarmStore>) {
    let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
    let factory = SessionFactory::per_activation(
        Arc::clone(&store),
        ActorServiceConfig::cluster_closed(),
        None,
    );
    (
        Arc::new(LocalSessionDirectory::with_options(
            factory,
            store.clone(),
            options,
        )),
        store,
    )
}

fn create_command(id: &LogicalId) -> CreateSessionCommand {
    CreateSessionCommand {
        logical_id: id.clone(),
        cwd: std::path::PathBuf::from("/tmp"),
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
        vault_ids: crate::vaults::session::VaultIds::Keep,
        vault_allowed_domains: None,
        root_session_id: None,
        defer_initial_turn: false,
    }
}

fn row(id: &LogicalId) -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: id.as_str().to_owned(),
        root_session_id: "0192f0c6-0000-7000-8000-0000000000c2".to_owned(),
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

fn submission(input_id: &str, kind: InputKind, text: &str) -> InputSubmission {
    InputSubmission {
        input_id: input_id.to_owned(),
        kind,
        mode: InputMode::Turn,
        text: Some(text.to_owned()),
        attachments: Vec::new(),
        plugin_selections: Vec::new(),
        original_draft: None,
    }
}

fn saturated_directory() -> (Arc<LocalSessionDirectory>, Arc<dyn SwarmStore>) {
    directory(LocalOptions {
        max_initializing: 1,
        max_init_waiters: 0,
        admission_wait_budget: Duration::from_millis(50),
        ..LocalOptions::default()
    })
}

#[tokio::test]
async fn a_saturated_pool_rejects_a_cold_create_without_a_host() {
    let (directory, store) = saturated_directory();
    let held = directory
        .admission()
        .acquire("key-holding-the-only-slot")
        .await
        .expect("held");
    let id = key("agent-admission-saturated");

    let error = directory
        .create_session(create_command(&id))
        .await
        .expect_err("the cold create is refused");
    assert_eq!(error.code(), ErrorCode::QueueUnavailable);
    assert_eq!(
        error.details()["operation"],
        json!("local_attach_admission")
    );
    assert_eq!(
        error.details()["reason"],
        json!("local_admission_saturated")
    );
    assert_eq!(error.details()["retryable"], json!(true));
    assert_eq!(error.details()["logicalId"], json!(id.as_str()));
    assert!(
        !directory.executor(&id).is_live(&id),
        "a refused create starts no host"
    );
    assert_eq!(directory.stats().admission_active, 1);
    assert_eq!(directory.stats().admission_waiting, 0);
    assert!(
        store
            .swarm_get_session(id.as_str())
            .await
            .expect("store read")
            .is_none(),
        "a refused create writes no identity row"
    );

    drop(held);
    assert_eq!(directory.stats().admission_active, 0);
}

#[tokio::test]
async fn a_cancel_is_served_while_the_admission_pool_is_full() {
    let (directory, store) = saturated_directory();
    let id = key("agent-control-under-saturation");
    store
        .swarm_upsert_session(row(&id))
        .await
        .expect("seed a session row");
    let held = directory
        .admission()
        .acquire("key-holding-the-only-slot")
        .await
        .expect("held");

    // Attaching a host for an ordinary input needs the pool.
    let refusal = directory
        .accept_input(&id, submission("input-user", InputKind::User, "hello"))
        .await
        .expect_err("a user input needs a host and a slot");
    assert_eq!(refusal.code(), ErrorCode::QueueUnavailable);
    assert_eq!(
        refusal.details()["reason"],
        json!("local_admission_saturated")
    );

    // Cancel is a control command: it neither needs nor waits for a slot.
    let outcome = directory
        .accept_input(
            &id,
            submission("input-cancel", InputKind::Control, "cancel"),
        )
        .await
        .expect("a cancel is served under saturation");
    assert_eq!(outcome.input_id, "input-cancel");
    assert_eq!(
        directory.stats().admission_active,
        1,
        "the control command took no slot"
    );
    assert_eq!(directory.stats().admission_waiting, 0);

    drop(held);
}

/// A store that parks the first `swarm_get_session` for one key.
///
/// The gate models a slow initialization step: the caller's future can leave
/// while the shared task is still inside it.
struct GatedInitStore {
    inner: MemorySwarmStore,
    gated_key: String,
    entered: Notify,
    release: Notify,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    other_reads: AtomicUsize,
    input_reads: AtomicUsize,
}

impl GatedInitStore {
    fn new(gated_key: &str) -> Self {
        Self {
            inner: MemorySwarmStore::new(),
            gated_key: gated_key.to_owned(),
            entered: Notify::new(),
            release: Notify::new(),
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            other_reads: AtomicUsize::new(0),
            input_reads: AtomicUsize::new(0),
        }
    }

    fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst)
    }

    fn max_in_flight(&self) -> usize {
        self.max_in_flight.load(Ordering::SeqCst)
    }

    fn other_reads(&self) -> usize {
        self.other_reads.load(Ordering::SeqCst)
    }
}

macro_rules! forward_store_methods {
    ($(async fn $method:ident($($arg:ident: $arg_type:ty),*) -> $ret:ty;)*) => {
        #[async_trait]
        impl SwarmStore for GatedInitStore {
            fn swarm_vaults(&self) -> Result<&dyn VaultStore, VaultError> {
                self.inner.swarm_vaults()
            }

            async fn swarm_get_session(
                &self,
                logical_id: &str,
            ) -> Result<Option<SwarmSessionRow>, StoreError> {
                if logical_id != self.gated_key {
                    self.other_reads.fetch_add(1, Ordering::SeqCst);
                    return self.inner.swarm_get_session(logical_id).await;
                }
                let in_flight = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_in_flight.fetch_max(in_flight, Ordering::SeqCst);
                self.entered.notify_waiters();
                self.release.notified().await;
                self.in_flight.fetch_sub(1, Ordering::SeqCst);
                self.inner.swarm_get_session(logical_id).await
            }

            async fn swarm_get_input(
                &self, logical_id: &str, input_id: &str,
            ) -> Result<Option<SwarmInputRow>, StoreError> {
                if logical_id == self.gated_key {
                    self.input_reads.fetch_add(1, Ordering::SeqCst);
                    self.release.notified().await;
                }
                self.inner.swarm_get_input(logical_id, input_id).await
            }

            async fn swarm_last_seq(&self, logical_id: &str) -> Result<u64, StoreError> {
                self.inner.swarm_last_seq(logical_id).await
            }

            $(async fn $method(&self, $($arg: $arg_type),*) -> $ret {
                self.inner.$method($($arg),*).await
            })*
        }
    };
}

forward_store_methods! {
    async fn swarm_upsert_session(row: SwarmSessionRow) -> Result<(), StoreError>;
    async fn swarm_create_hosted_session(row: SwarmSessionRow, binding: SwarmBindingRow, require_existing: bool) -> Result<(), StoreError>;
    async fn swarm_update_session(update: SwarmSessionUpdate) -> Result<(), StoreError>;
    async fn swarm_patch_session(patch: SwarmSessionPatch) -> Result<(), StoreError>;
    async fn swarm_list_sessions(window: &SessionsWindow) -> Result<Vec<SwarmSessionRow>, StoreError>;
    async fn swarm_unsettled_sessions(after: Option<&str>, limit: u32) -> Result<Vec<SwarmSessionRow>, StoreError>;
    async fn swarm_delete_session(logical_id: &str) -> Result<(), StoreError>;
    async fn swarm_append_item(row: SwarmItemRow) -> Result<(), StoreError>;
    async fn swarm_append_items(rows: &[SwarmItemRow], progress: Option<SwarmSessionUpdate>) -> Result<(), StoreError>;
    async fn swarm_items_after(logical_id: &str, after: u64, limit: u32) -> Result<Vec<SwarmItemRow>, StoreError>;
    async fn swarm_items_before(logical_id: &str, before: Option<u64>, limit: u32) -> Result<Vec<SwarmItemRow>, StoreError>;
    async fn swarm_item_page(logical_id: &str, order: ItemOrder, after: Option<u64>, limit: u32) -> Result<SwarmItemPage, StoreError>;
    async fn swarm_get_item(logical_id: &str, item_id: &str) -> Result<Option<SwarmItemRow>, StoreError>;
    async fn swarm_put_input(row: SwarmInputRow) -> Result<InputPut, StoreError>;
    async fn swarm_set_input_state(logical_id: &str, input_id: &str, state: InputState) -> Result<bool, StoreError>;
    async fn swarm_put_binding(row: SwarmBindingRow) -> Result<(), StoreError>;
    async fn swarm_get_binding(logical_env_id: &str) -> Result<Option<SwarmBindingRow>, StoreError>;
    async fn swarm_environment_in_use(logical_env_id: &str) -> Result<bool, StoreError>;
    async fn swarm_delete_binding_if_unreferenced(logical_env_id: &str) -> Result<bool, StoreError>;
    async fn swarm_list_bindings(after: Option<&str>, order: ItemOrder, limit: u32) -> Result<Vec<SwarmBindingRow>, StoreError>;
    async fn swarm_upsert_turn(row: SwarmTurnRow) -> Result<(), StoreError>;
    async fn swarm_record_turn_usage(logical_id: &str, turn_id: &str, created_at: i64, started_at: Option<i64>, usage: &serde_json::Value) -> Result<(), StoreError>;
    async fn swarm_get_turn(logical_id: &str, turn_id: &str) -> Result<Option<SwarmTurnRow>, StoreError>;
    async fn swarm_latest_failed_turn(logical_id: &str) -> Result<Option<SwarmTurnRow>, StoreError>;
    async fn swarm_turn_page(logical_id: &str, window: &TurnsWindow) -> Result<Vec<SwarmTurnRow>, StoreError>;
    async fn swarm_session_usage_turns(logical_id: &str, limit: u32) -> Result<Vec<SwarmTurnUsageRow>, StoreError>;
    async fn swarm_turn_usage_window(start_at: i64, end_at: i64, limit: u32) -> Result<Vec<SwarmTurnUsageRow>, StoreError>;
    async fn swarm_close_open_turns(logical_id: &str, status: TurnStatus, completed_at: i64, error: Option<serde_json::Value>) -> Result<u64, StoreError>;
    async fn swarm_transition_turns(logical_id: &str, turn_id: Option<&str>, transition: crate::store::TurnTransition) -> Result<u64, StoreError>;
    async fn swarm_has_open_turn(logical_id: &str) -> Result<bool, StoreError>;
}

/// The initialization task owns the cold-key slot, not the caller: a waiter
/// that leaves must not let a second key initialize past the capacity.
#[tokio::test]
async fn an_abandoned_waiter_does_not_free_the_initializing_key_slot() {
    let store = Arc::new(GatedInitStore::new("agent-slot-a"));
    let store_port: Arc<dyn SwarmStore> = store.clone();
    let factory = SessionFactory::per_activation(
        Arc::clone(&store_port),
        ActorServiceConfig::cluster_closed(),
        None,
    );
    let directory = Arc::new(LocalSessionDirectory::with_options(
        factory,
        store_port,
        LocalOptions {
            max_initializing: 1,
            max_init_waiters: 4,
            admission_wait_budget: Duration::from_secs(5),
            init_wait_budget: Duration::from_secs(5),
            ..LocalOptions::default()
        },
    ));
    let a = key("agent-slot-a");
    let b = key("agent-slot-b");
    let a_executor = directory.executor(&a);
    let b_executor = directory.executor(&b);

    let first = tokio::spawn(async move { a_executor.ensure_live(&a).await });
    wait_until("the first initialization is inside the store", || {
        store.in_flight() == 1
    })
    .await;

    // The waiter leaves; the shared task keeps assembling and must keep the
    // only slot.
    first.abort();
    assert!(first.await.expect_err("aborted").is_cancelled());
    assert_eq!(
        directory.stats().admission_active,
        1,
        "the running initialization still owns the key slot"
    );

    let second = tokio::spawn(async move { b_executor.ensure_live(&b).await });
    wait_until("the second key waits for the slot", || {
        directory.stats().admission_waiting == 1
    })
    .await;
    assert_eq!(
        store.max_in_flight(),
        1,
        "capacity 1 must never run two initializations at once"
    );
    assert_eq!(
        store.other_reads(),
        0,
        "the second key never reached the store"
    );

    // Releasing the first initialization publishes its result, then the
    // second key is admitted and reads the store itself.
    store.release.notify_waiters();
    let second_result = tokio::time::timeout(Duration::from_secs(2), second)
        .await
        .expect("the second initialization finishes")
        .expect("join");
    assert!(
        !second_result.expect("the missing row is not an error"),
        "a key without a row has no host to attach"
    );
    assert_eq!(store.other_reads(), 1, "the second key ran after the first");
    wait_until("the pool is empty", || {
        directory.stats().admission_active == 0
    })
    .await;
    assert_eq!(store.in_flight(), 0);
    assert_eq!(store.max_in_flight(), 1);
}

/// Pre-admission waiting belongs to the caller: if its last caller gives up,
/// the queue position is released instead of saturating the pool until timeout.
#[tokio::test]
async fn an_abandoned_queued_waiter_releases_its_admission_spot() {
    let (directory, _store) = directory(LocalOptions {
        max_initializing: 1,
        max_init_waiters: 1,
        admission_wait_budget: Duration::from_secs(5),
        init_wait_budget: Duration::from_secs(5),
        ..LocalOptions::default()
    });
    let held = directory
        .admission()
        .acquire("key-holding-the-only-slot")
        .await
        .expect("held");
    let queued = key("agent-queued-abandoned");
    let replacement = key("agent-queued-replacement");

    let queued_executor = directory.executor(&queued);
    let first = tokio::spawn(async move { queued_executor.ensure_live(&queued).await });
    wait_until("the queued caller waits for admission", || {
        directory.stats().admission_waiting == 1
    })
    .await;

    first.abort();
    assert!(first.await.expect_err("aborted").is_cancelled());
    wait_until("the abandoned queue position is released", || {
        directory.stats().admission_waiting == 0
    })
    .await;

    // The freed position must admit a replacement instead of saturating it.
    let replacement_executor = directory.executor(&replacement);
    let second = tokio::spawn(async move { replacement_executor.ensure_live(&replacement).await });
    wait_until("the replacement queues for the only slot", || {
        directory.stats().admission_waiting == 1
    })
    .await;
    drop(held);

    let result = tokio::time::timeout(Duration::from_secs(2), second)
        .await
        .expect("the replacement finishes")
        .expect("join");
    assert!(
        !result.expect("a key without a row has no host to attach"),
        "the replacement key acquired its slot and found no host"
    );
    wait_until("the pool is empty", || {
        directory.stats().admission_active == 0
    })
    .await;
}

/// Queued duplicates share FIFO position even when all slots are occupied.
#[tokio::test(start_paused = true)]
async fn queued_followers_share_one_position_and_one_reserved_slot() {
    let admission = admission(1, 2, 1_000);
    let held = admission.acquire("occupied").await.unwrap();
    let mut first = Box::pin(admission.acquire("shared"));
    let mut follower = Box::pin(admission.acquire("shared"));
    let mut tail = Box::pin(admission.acquire("tail"));
    assert!(futures::poll!(&mut first).is_pending());
    assert!(futures::poll!(&mut follower).is_pending());
    assert_eq!(admission.stats(), (1, 1));
    assert!(futures::poll!(&mut tail).is_pending());
    drop(first);
    assert_eq!(admission.stats(), (1, 2));
    drop(held);
    assert_eq!(admission.stats(), (1, 1));
    assert!(futures::poll!(&mut tail).is_pending());
    // Losing the last waiter after reservation must hand off to the next key.
    drop(follower);
    let permit = tail.await.expect("FIFO transfer");
    assert_eq!(admission.stats(), (1, 0));
    drop(permit);
    assert_eq!(admission.stats(), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn releasing_two_slots_before_waiters_poll_grants_both_in_fifo_order() {
    let admission = admission(2, 2, 1_000);
    let a = admission.acquire("a").await.unwrap();
    let b = admission.acquire("b").await.unwrap();
    let mut c = Box::pin(admission.acquire("c"));
    let mut d = Box::pin(admission.acquire("d"));
    assert!(futures::poll!(&mut c).is_pending());
    assert!(futures::poll!(&mut d).is_pending());
    drop((a, b));
    // Reverse wake order previously stranded D after C popped the queue.
    let d = d.await.unwrap();
    let c = c.await.unwrap();
    assert_eq!(admission.stats(), (2, 0));
    drop((c, d));
    assert_eq!(admission.stats(), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn process_drain_stops_queue_and_new_generation_admission() {
    let (directory, _) = directory(LocalOptions {
        max_initializing: 1,
        max_init_waiters: 1,
        ..LocalOptions::default()
    });
    let id = key("agent-drain-existing");
    let entry = directory.entry_for(&id);
    let held = directory.admission().acquire("held").await.unwrap();
    let mut queued = Box::pin(directory.admission().acquire("queued"));
    assert!(futures::poll!(&mut queued).is_pending());
    let reports = directory
        .shutdown_all_and_settle(Duration::from_secs(1))
        .await;
    assert!(reports.is_empty());
    assert!(entry.executor().is_retired());
    assert_eq!(directory.stats().entries, 0);
    assert_eq!(
        queued.await.unwrap_err().details()["reason"],
        "generation_closed"
    );
    drop(held);
    assert_eq!(directory.admission().stats(), (0, 0));
    for id in [id, key("agent-drain-new")] {
        let error = directory
            .create_session(create_command(&id))
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::QueueUnavailable);
        assert_eq!(error.details()["reason"], "generation_closed");
    }
    assert_eq!(directory.stats().generations, 1);
}

/// A parked durable probe must not serialize other keys; timing it out reopens
/// the same generation and re-arms the deadline without losing stop ownership.
#[tokio::test(start_paused = true)]
async fn idle_probe_timeout_is_isolated_to_one_key() {
    let blocked = key("agent-a");
    let free = key("agent-b");
    let store = Arc::new(GatedInitStore::new(blocked.as_str()));
    let port: Arc<dyn SwarmStore> = store.clone();
    let factory =
        SessionFactory::per_activation(port.clone(), ActorServiceConfig::cluster_closed(), None);
    let directory = LocalSessionDirectory::with_idle(
        factory,
        port,
        LocalOptions {
            idle_after: Some(Duration::from_secs(1)),
            retire_grace: Duration::from_secs(3),
            ..LocalOptions::default()
        },
    );
    let first = directory.entry_for(&blocked);
    let second = directory.entry_for(&free);
    tokio::time::advance(Duration::from_secs(1)).await;
    let scheduler = directory.idle_scheduler().unwrap();
    let mut sweep = Box::pin(scheduler.sweep_once(tokio::time::Instant::now()));
    assert!(futures::poll!(&mut sweep).is_pending());
    assert_eq!(store.in_flight(), 1);
    assert_eq!(second.observe().0, super::EntryState::Removed);
    sweep.await;
    assert_eq!(first.observe().0, super::EntryState::Live);
    assert_eq!(directory.stats().entries, 1);
    assert_eq!(directory.armed_deadlines(), 1);
}

/// Losing the HTTP caller after deletion starts cannot release its close guard.
#[tokio::test]
async fn dropping_delete_does_not_reopen_a_partially_deleted_generation() {
    let id = key("agent-delete-disconnected");
    let store = Arc::new(GatedInitStore::new(id.as_str()));
    store.inner.swarm_upsert_session(row(&id)).await.unwrap();
    let port: Arc<dyn SwarmStore> = store.clone();
    let factory =
        SessionFactory::per_activation(port.clone(), ActorServiceConfig::cluster_closed(), None);
    let directory = Arc::new(LocalSessionDirectory::new(factory, port));
    let first = directory.entry_for(&id);
    let deletion = tokio::spawn({
        let id = id.clone();
        let directory = Arc::clone(&directory);
        async move { directory.delete_session(&id).await }
    });
    wait_until("delete entered activation", || store.in_flight() > 0).await;
    deletion.abort();
    assert!(deletion.await.unwrap_err().is_cancelled());
    assert!(matches!(
        first.observe().0,
        super::EntryState::Closing { .. }
    ));
    wait_until("detached deletion settled", || {
        store.release.notify_waiters();
        first.observe().0 == super::EntryState::Removed
    })
    .await;
    assert_eq!(directory.stats().entries, 0);
    assert!(store
        .inner
        .swarm_get_session(id.as_str())
        .await
        .unwrap()
        .is_none());
}

#[tokio::test(start_paused = true)]
async fn a_cold_create_burst_does_not_allocate_unadmitted_executors() {
    let (directory, _) = directory(LocalOptions {
        max_initializing: 1,
        max_init_waiters: 1,
        ..LocalOptions::default()
    });
    let held = directory.admission().acquire("held").await.unwrap();
    let mut queued = Box::pin(directory.create_session(create_command(&key("agent-queued"))));
    assert!(futures::poll!(&mut queued).is_pending());
    for i in 0..128 {
        let id = key(&format!("agent-rejected-{i}"));
        let error = directory
            .create_session(create_command(&id))
            .await
            .unwrap_err();
        assert_eq!(error.details()["reason"], "local_admission_saturated");
        assert!(
            matches!(directory.open_stream(&id).await, Err(e) if e.code() == ErrorCode::QueueUnavailable)
        );
    }
    drop(queued);
    drop(held);
    assert_eq!(directory.admission().stats(), (0, 0));
    assert_eq!(directory.stats().generations, 0);
}

/// The single cold-key permit is needed for activation and assembly only.
/// Park A at its initial input receipt lookup and let B register a new stream.
#[tokio::test]
async fn slow_initial_input_does_not_hold_the_cold_key_slot() {
    let a = key("agent-slow-opener");
    let b = key("agent-unblocked");
    let store = Arc::new(GatedInitStore::new(a.as_str()));
    store.inner.swarm_upsert_session(row(&a)).await.unwrap();
    let port: Arc<dyn SwarmStore> = store.clone();
    let factory =
        SessionFactory::per_activation(port.clone(), ActorServiceConfig::cluster_closed(), None);
    let directory = Arc::new(LocalSessionDirectory::with_options(
        factory,
        port,
        LocalOptions {
            max_initializing: 1,
            max_init_waiters: 0,
            ..LocalOptions::default()
        },
    ));
    let mut command = create_command(&a);
    command.initial_input = Some("initial message".to_owned());
    let opener = tokio::spawn({
        let directory = directory.clone();
        async move { directory.create_session(command).await }
    });
    wait_until("activation holds the cold-key slot", || {
        store.in_flight() == 1
    })
    .await;
    assert_eq!(directory.admission().stats(), (1, 0));
    assert!(
        matches!(directory.open_stream(&b).await, Err(e) if e.code() == ErrorCode::QueueUnavailable)
    );
    directory
        .entry_for(&a)
        .executor()
        .install_test_host(&a, true);
    wait_until("opener is waiting for its input receipt", || {
        if store.input_reads.load(Ordering::SeqCst) != 0 {
            return true;
        }
        store.release.notify_waiters();
        false
    })
    .await;
    assert_eq!(directory.admission().stats(), (0, 0));
    let stream = directory
        .open_stream(&b)
        .await
        .expect("B can enter before A settles");
    assert!(!opener.is_finished());
    opener.abort();
    assert!(opener.await.unwrap_err().is_cancelled());
    drop(stream);
    assert_eq!(directory.admission().stats(), (0, 0));
}
