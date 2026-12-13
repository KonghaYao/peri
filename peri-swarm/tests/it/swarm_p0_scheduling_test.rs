//! Swarm 65 P0: the two cross-key scheduling baselines.
//!
//! Both cases drive production assembly: the shared `ProductionSwarmService`
//! over Mini's keyed `LocalSessionDirectory`. Each `logicalId` owns one executor,
//! so a session blocked inside the store must not prevent an unrelated session
//! from making progress. These tests hold A at a store read and require B to
//! settle first; the same cases were red while one multi-key executor held a
//! process-wide `create_lock`/`attach_lock`.
//!
//! ```sh
//! ulimit -n 4096
//! ./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- \
//!     swarm_p0_scheduling_test
//! ```

use std::sync::Arc;
use std::time::Duration;

use peri_swarm::actor::service::{ActorServiceConfig, LocalSessionDirectory, SessionFactory};
use peri_swarm::domain::{
    ContentBlock, EnvironmentKind, ErrorCode, InputKind, InputMode, InputSubmission, LogicalId,
    SessionState,
};
use peri_swarm::service::{CreateSessionCommand, ProductionSwarmService, SwarmService};
use peri_swarm::store::{MemorySwarmStore, SwarmStore};
use peri_swarm::vaults::session::VaultIds;

use crate::swarm_fixture::{ApprovalSeed, GateMethod, GatedStore, SessionSeed};

const ROOT_A: &str = "0192f0c5-0000-7000-8000-00000000aa01";
const ROOT_B: &str = "0192f0c5-0000-7000-8000-00000000aa02";
/// The deployment model is fixed per service; a request/row that names another
/// one stops after the gate, before any ACP host is spawned. That makes B's
/// settlement an observable "passed the key's own path" signal with no model
/// traffic.
const CONFIGURED_MODEL: &str = "configured-model";
const OTHER_MODEL: &str = "other-model";
/// Green B does only in-memory reads and one validation error. Red B waits for
/// A's lock, so a few hundred milliseconds cleanly separates the two.
const SETTLE_WINDOW: Duration = Duration::from_millis(300);

fn service_config(tmp: &tempfile::TempDir) -> ActorServiceConfig {
    ActorServiceConfig {
        // No real model is called: every path stops at the model check below.
        settings_json: Some("{}".to_owned()),
        session_store_path: Some(tmp.path().join("threads.db")),
        model: Some(CONFIGURED_MODEL.to_owned()),
        channel_capacity: 16,
        ..ActorServiceConfig::cluster_closed()
    }
}

/// Production Mini assembly for one test store: one factory, one directory,
/// one shared service.
fn production_service(
    store: Arc<dyn SwarmStore>,
    tmp: &tempfile::TempDir,
) -> Arc<ProductionSwarmService<Arc<LocalSessionDirectory>>> {
    let factory = SessionFactory::per_activation(Arc::clone(&store), service_config(tmp), None);
    let directory = Arc::new(LocalSessionDirectory::new(factory, Arc::clone(&store)));
    Arc::new(ProductionSwarmService::with_commands(
        store, None, directory,
    ))
}

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
}

fn create_command(logical: &LogicalId, cwd: &std::path::Path) -> CreateSessionCommand {
    CreateSessionCommand {
        logical_id: logical.clone(),
        cwd: cwd.to_path_buf(),
        model: Some(OTHER_MODEL.to_owned()),
        instructions: None,
        mcp_tools: Vec::new(),
        metadata: Default::default(),
        prompt_cache_options: Default::default(),
        initial_input: None,
        initial_input_id: None,
        saved_agent: None,
        environment: EnvironmentKind::None,
        environment_id: None,
        vault_ids: VaultIds::Keep,
        vault_allowed_domains: None,
        root_session_id: None,
        defer_initial_turn: false,
    }
}

fn user_input(id: &str, text: &str) -> InputSubmission {
    InputSubmission {
        input_id: id.to_owned(),
        kind: InputKind::User,
        mode: InputMode::Turn,
        text: Some(text.to_owned()),
        attachments: Vec::<ContentBlock>::new(),
        plugin_selections: Vec::new(),
        original_draft: None,
    }
}

/// Resolve either the early result or the handle left for after `release`.
async fn settle_before_release<T>(
    task: &mut tokio::task::JoinHandle<T>,
) -> (Option<Result<T, tokio::task::JoinError>>, bool) {
    match tokio::time::timeout(SETTLE_WINDOW, &mut *task).await {
        Ok(joined) => (Some(joined), true),
        Err(_) => (None, false),
    }
}

#[tokio::test]
async fn cross_key_create_is_not_serialized() {
    let tmp = tempdir();
    let gated = Arc::new(GatedStore::new(Arc::new(MemorySwarmStore::new())));
    let service = production_service(gated.port(), &tmp);
    let a = LogicalId::parse("agent-create-a").expect("A logical id");
    let b = LogicalId::parse("agent-create-b").expect("B logical id");

    // A holds its own executor's create lock while parked in its first store
    // read.
    let a_gate = gated.gate(GateMethod::GetSession, a.as_str());
    let a_task = {
        let service = Arc::clone(&service);
        let command = create_command(&a, tmp.path());
        tokio::spawn(async move { service.create_session(command).await })
    };
    assert!(
        a_gate.entered(Duration::from_secs(5)).await,
        "A never reached swarm_get_session; the fixture or the create path changed"
    );

    // B is an unrelated key with its own executor; it must not wait for A.
    let mut b_task = {
        let service = Arc::clone(&service);
        let command = create_command(&b, tmp.path());
        tokio::spawn(async move { service.create_session(command).await })
    };
    let (b_before_release, b_settled) = settle_before_release(&mut b_task).await;
    a_gate.release();

    let a_result = a_task.await.expect("A task join");
    let b_joined = match b_before_release {
        Some(joined) => joined,
        None => b_task.await,
    }
    .expect("B task join");

    // Both stop at the model check, after their own key-specific store read.
    // A's failure only proves the gate was released; B's result is what the
    // baseline is about.
    assert!(
        a_result.is_err(),
        "A should stop at the configured-model check after release"
    );
    let b_error = match b_joined {
        Ok(_) => panic!("B unexpectedly created a session without a live model"),
        Err(error) => error,
    };
    assert_eq!(
        b_error.code(),
        ErrorCode::ModelNotSupported,
        "B must fail at the model check (proof it passed the create path), got {b_error}"
    );
    assert!(
        b_settled,
        "cross-key create was serialized: B did not settle while A was blocked in \
         swarm_get_session (the create lock must be scoped to A's executor)"
    );
}

#[tokio::test]
async fn cross_key_cold_attach_is_not_serialized() {
    let tmp = tempdir();
    let gated = Arc::new(GatedStore::new(Arc::new(MemorySwarmStore::new())));
    let a = LogicalId::parse("agent-attach-a").expect("A logical id");
    let b = LogicalId::parse("agent-attach-b").expect("B logical id");
    for (logical, root) in [(a.as_str(), ROOT_A), (b.as_str(), ROOT_B)] {
        SessionSeed {
            logical_id: logical,
            root_session_id: root,
            cwd: tmp.path(),
            model: Some(OTHER_MODEL),
        }
        .apply(gated.as_ref())
        .await
        .expect("seed idle session");
    }
    let service = production_service(gated.port(), &tmp);

    // A cold-attaches first. Its executor holds the attach lock while deciding
    // whether the persisted turn needs recovery.
    let a_gate = gated.gate(GateMethod::HasOpenTurn, a.as_str());
    let a_task = {
        let service = Arc::clone(&service);
        let input = user_input("input-attach-a", "hello from A");
        tokio::spawn(async move { service.submit_input(&a, input).await })
    };
    assert!(
        a_gate.entered(Duration::from_secs(5)).await,
        "A never reached swarm_has_open_turn; the fixture or the attach path changed"
    );

    // B has no live runtime either. It needs its own attach path, not A's turn.
    let mut b_task = {
        let service = Arc::clone(&service);
        let input = user_input("input-attach-b", "hello from B");
        tokio::spawn(async move { service.submit_input(&b, input).await })
    };
    let (b_before_release, b_settled) = settle_before_release(&mut b_task).await;
    a_gate.release();

    let a_result = a_task.await.expect("A task join");
    let b_joined = match b_before_release {
        Some(joined) => joined,
        None => b_task.await,
    }
    .expect("B task join");

    assert!(
        a_result.is_err(),
        "A should stop at the configured-model check after release"
    );
    let b_error = match b_joined {
        Ok(_) => panic!("B unexpectedly attached without a live model"),
        Err(error) => error,
    };
    assert_eq!(
        b_error.code(),
        ErrorCode::ModelNotSupported,
        "B must fail at the model check (proof it passed the attach path), got {b_error}"
    );
    assert!(
        b_settled,
        "cross-key cold attach was serialized: B did not settle while A was blocked in \
         swarm_has_open_turn (the attach lock must be scoped to A's executor)"
    );
}

/// Non-ignored fixture smoke: the gate blocks one read, the approval seed has
/// the recovery shape, and neither helper touches production code.
#[tokio::test]
async fn fixture_gate_and_approval_seed_smoke() {
    let tmp = tempdir();
    let store = Arc::new(GatedStore::new(Arc::new(MemorySwarmStore::new())));
    let seed = ApprovalSeed {
        turn_id: "turn_smoke",
        request_id: "appr_smoke",
        input_id: "input_smoke",
        ..ApprovalSeed::new("agent-smoke", ROOT_A, tmp.path())
    };
    seed.apply(store.as_ref()).await.expect("approval seed");

    let row = store
        .swarm_get_session("agent-smoke")
        .await
        .expect("session read")
        .expect("seeded session");
    assert_eq!(row.state, SessionState::Idle);
    assert!(
        store
            .swarm_has_open_turn("agent-smoke")
            .await
            .expect("open turn read"),
        "the waiting turn keeps the approval recovery path eligible"
    );
    let items = store
        .swarm_items_after("agent-smoke", 0, 10)
        .await
        .expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].payload["type"], "mcp_approval_request");
    assert_eq!(items[0].payload["state"], "pending");
    assert_eq!(items[0].payload["requestId"], "appr_smoke");
    assert_eq!(items[0].payload["turnId"], "turn_smoke");
    assert_eq!(items[0].payload["turnRequestId"], "input_smoke");

    let gate = store.gate(GateMethod::LastSeq, "agent-smoke");
    let last = tokio::spawn({
        let store = Arc::clone(&store);
        async move { store.swarm_last_seq("agent-smoke").await }
    });
    assert!(
        gate.entered(Duration::from_secs(1)).await,
        "the gate must report entry before release"
    );
    gate.release();
    assert_eq!(last.await.expect("last-seq task").expect("last seq"), 1);
}
