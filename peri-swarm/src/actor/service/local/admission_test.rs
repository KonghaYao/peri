//! 有界准入：唯一键洪峰、FIFO、等待者放弃、控制命令旁路。
//!
//! 前四条直接驱动 [`LocalAdmission`]（不涉及 ACP）；后两条把池子灌满后走真实的
//! 目录与执行者入口，证明饱和错误含 `reason`、不落身份行也不建宿主，且控制命令
//! 不受满许可影响。

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::oneshot;

use super::{LocalAdmission, LocalOptions};
use crate::actor::service::{ActorServiceConfig, LocalSessionDirectory, SessionFactory};
use crate::domain::{
    ActorKey, EnvironmentKind, EnvironmentRef, ErrorCode, InputKind, InputMode, InputSubmission,
    LogicalId, SessionState,
};
use crate::service::{CreateSessionCommand, SessionCommands};
use crate::store::{MemorySwarmStore, SwarmSessionRow, SwarmStore};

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
