//! Saved-Agent `new_session` delivery and automation error classification
//! (`plan §5`).
//!
//! These cases share their fixture with `delivery_test`: the memory store is
//! the production v3 implementation, and the delivery target is the real
//! `InMemorySwarmService` over that same store. The saved selector therefore
//! goes through the production `resolve_create` (one registry read, the shared
//! applicability matrix, a frozen snapshot) instead of a stub that could fake
//! the preflight. Ticks still run through `Scheduler::run_once`.

use super::*;

use std::path::Path;

use crate::domain::{
    AgentDefinition, AgentPatch, AgentRow, ItemKind, SavedAgentSelection, UpdateField,
};
use crate::scheduler::delivery::{agent_failure, deliver_invocation, DeliveryResult};
use crate::service::{InMemorySwarmService, ServiceConfig, SwarmService};
use crate::store::AgentStore;

fn saved_target(agent_id: &str) -> AutomationTarget {
    AutomationTarget::NewSession {
        agent: None,
        agent_id: Some(agent_id.to_owned()),
        environment: AutomationEnvironment::None,
        input: input("hello"),
        metadata: BTreeMap::new(),
        vault_ids: Vec::new(),
        session_id: None,
    }
}

async fn store_saved_agent(
    store: &MemorySwarmStore,
    id: &str,
    model: &str,
    instructions: Option<&str>,
) {
    let mut definition = AgentDefinition::new(model);
    definition.instructions = instructions.map(str::to_owned);
    store
        .create_agent(AgentRow {
            id: id.to_owned(),
            created_at: NOW - 10,
            updated_at: NOW - 10,
            definition,
        })
        .await
        .expect("store the saved agent");
}

fn real_service(store: &Arc<MemorySwarmStore>) -> Arc<dyn SwarmService> {
    let concrete: Arc<MemorySwarmStore> = Arc::clone(store);
    let store: Arc<dyn SwarmStore> = concrete;
    Arc::new(InMemorySwarmService::new(store, ServiceConfig::default()))
}

fn real_scheduler(
    service: Arc<dyn SwarmService>,
    store: Arc<MemorySwarmStore>,
    workspace_root: &Path,
    max_attempts: u32,
) -> Scheduler {
    let targets: Arc<dyn DeliveryTargets> = Arc::new(service);
    let store: Arc<dyn SwarmStore> = store;
    Scheduler::new(
        targets,
        store,
        workspace_root.to_path_buf(),
        config(max_attempts),
    )
}

fn derived_logical_id(invocation: &InvocationRow) -> LogicalId {
    LogicalId::derived_from_idempotency_key(&format!("automation-session:{}", invocation.id))
}

/// A create with an initial input owns its first turn; wait for the terminal so
/// a follow-up delivery attaches an idle session instead of `turn_in_progress`.
async fn wait_idle(store: &MemorySwarmStore, logical_id: &str) {
    for _ in 0..400 {
        let state = store
            .swarm_get_session(logical_id)
            .await
            .expect("session read")
            .map(|row| row.state);
        if state == Some(SessionState::Idle) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the deferred turn did not settle");
}

async fn user_items_with_receipt(
    store: &MemorySwarmStore,
    logical_id: &str,
    input_id: &str,
) -> usize {
    store
        .swarm_items_after(logical_id, 0, 100)
        .await
        .expect("items")
        .into_iter()
        .filter(|row| row.kind == ItemKind::Message)
        .filter(|row| row.payload.get("inputId").and_then(|id| id.as_str()) == Some(input_id))
        .count()
}

async fn user_inputs_len(store: &MemorySwarmStore, logical_id: &str) -> usize {
    store
        .swarm_items_after(logical_id, 0, 100)
        .await
        .expect("items")
        .into_iter()
        .filter(|row| row.kind == ItemKind::Message)
        .filter(|row| row.payload.get("role").and_then(|role| role.as_str()) == Some("user"))
        .count()
}

fn assert_agent_config_unsupported(result: DeliveryResult) {
    match result {
        DeliveryResult::Failed { error, pause } => {
            assert_eq!(error.code, "agent_config_unsupported");
            assert!(!pause, "an unsupported agent never pauses the automation");
        }
        other => panic!("expected a terminal agent failure, got {other:?}"),
    }
}

#[tokio::test]
async fn a_saved_target_forwards_the_selector_without_an_agents_port() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    store_saved_agent(&store, "agent_saved", "gpt-5", Some("saved instructions")).await;
    // The registry port is detached after the automation row exists: a
    // scheduler-side read would turn this delivery into a retry instead of
    // forwarding the selector untouched.
    store.detach_agents_port();
    let targets = Arc::new(StubTargets::default());
    targets.created("agent-saved");
    let target = saved_target("agent_saved");
    store
        .create_automation(automation("auto_saved", periodic(), NOW - 1, target))
        .await
        .unwrap();
    let scheduler = scheduler(
        Arc::clone(&targets),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(NOW).await.expect("tick");

    let invocation = &invocations(&store, "auto_saved").await[0];
    assert_eq!(invocation.status, InvocationStatus::Completed);
    assert_eq!(invocation.session_id.as_deref(), Some("agent-saved"));
    let commands = targets.commands.lock().unwrap();
    let command = &commands[0];
    let selection = command.saved_agent.as_ref().expect("saved selector");
    assert_eq!(*selection, SavedAgentSelection::automation("agent_saved"));
    assert_eq!(
        selection.overrides,
        crate::domain::SessionAgentOverrides::default(),
        "automation deliveries carry no session-local overrides"
    );
    assert_eq!(command.model, None);
    assert_eq!(command.instructions, None);
    assert!(command.mcp_tools.is_empty());
    assert!(command.defer_initial_turn);
    assert_eq!(
        command.logical_id,
        derived_logical_id(invocation),
        "the deterministic session identity is unchanged"
    );
    assert_eq!(
        command.initial_input_id.as_deref(),
        Some(
            crate::domain::input_id::input_id_for_key(
                &command.logical_id,
                &format!("automation:{}", invocation.id)
            )
            .as_str()
        ),
        "a retried delivery reuses the same first-input receipt"
    );
}

#[tokio::test]
async fn an_inline_target_still_creates_a_root_session() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let service = real_service(&store);
    store
        .create_automation(automation(
            "auto_inline",
            periodic(),
            NOW - 1,
            new_session_target(),
        ))
        .await
        .unwrap();
    let scheduler = real_scheduler(service, Arc::clone(&store), workspace.path(), 5);

    scheduler.run_once(NOW).await.expect("tick");

    let invocation = &invocations(&store, "auto_inline").await[0];
    assert_eq!(invocation.status, InvocationStatus::Completed);
    let logical_id = derived_logical_id(invocation);
    let row = store
        .swarm_get_session(logical_id.as_str())
        .await
        .expect("session read")
        .expect("inline create writes a session row");
    assert_eq!(row.agent_id, crate::domain::SESSION_AGENT_ROOT_ID);
    assert_eq!(row.model.as_deref(), Some("gpt-5"));
    assert_eq!(row.instructions.as_deref(), Some("be terse"));
}

#[tokio::test]
async fn a_legacy_root_row_rejects_a_saved_retry_of_the_same_invocation() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let service = real_service(&store);
    store_saved_agent(&store, "agent_saved", "gpt-5", None).await;
    store
        .create_automation(automation(
            "auto_legacy",
            periodic(),
            NOW + 3600,
            new_session_target(),
        ))
        .await
        .unwrap();
    let invocation = queued_invocation("auto_legacy", None);
    let logical_id = derived_logical_id(&invocation);
    store.create_invocation(invocation.clone()).await.unwrap();
    let targets: Arc<dyn DeliveryTargets> = Arc::new(Arc::clone(&service));

    // The first attempt was an inline delivery: the row is a legacy `root`
    // session, like every pre-v4 automation session.
    let first = deliver_invocation(
        targets.as_ref(),
        workspace.path(),
        &stored(&store, "auto_legacy").await,
        &invocation,
    )
    .await;
    assert!(
        matches!(first, DeliveryResult::Completed { .. }),
        "{first:?}"
    );
    wait_idle(&store, logical_id.as_str()).await;
    let root_row = store
        .swarm_get_session(logical_id.as_str())
        .await
        .expect("session read")
        .expect("inline create writes a session row");
    assert_eq!(root_row.agent_id, crate::domain::SESSION_AGENT_ROOT_ID);

    // A later target edit points the same invocation at a saved agent. The
    // retry must surface the identity conflict instead of backfilling or
    // replaying the input into a second session.
    let current = stored(&store, "auto_legacy").await;
    store
        .update_automation(
            "auto_legacy",
            AutomationPatch {
                target: Some(saved_target("agent_saved")),
                expected: Some(AutomationExpectation {
                    schedule: current.schedule,
                    next_run_at: current.next_run_at,
                    target: current.target,
                }),
                ..AutomationPatch::default()
            },
        )
        .await
        .expect("switch the target");
    let retried = deliver_invocation(
        targets.as_ref(),
        workspace.path(),
        &stored(&store, "auto_legacy").await,
        &invocation,
    )
    .await;
    match retried {
        DeliveryResult::Failed { error, pause } => {
            assert_eq!(error.code, "identity_conflict");
            assert!(!pause);
        }
        other => panic!("expected an explicit identity conflict, got {other:?}"),
    }
    let row = store
        .swarm_get_session(logical_id.as_str())
        .await
        .expect("session read")
        .expect("the legacy row is not reopened");
    assert_eq!(row, root_row, "no backfill and no second session row");
    assert_eq!(
        user_inputs_len(&store, logical_id.as_str()).await,
        1,
        "the retry cannot replay a second initial user item"
    );
}

#[tokio::test]
async fn a_saved_agent_that_no_longer_applies_fails_with_a_stable_code() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let service = real_service(&store);
    let mut definition = AgentDefinition::new("gpt-5");
    definition.multi_agent = MultiAgent {
        enabled: true,
        max_concurrent_subagents: Some(2),
    };
    store
        .create_agent(AgentRow {
            id: "agent_saved".to_owned(),
            created_at: NOW - 10,
            updated_at: NOW - 10,
            definition,
        })
        .await
        .unwrap();
    store
        .create_automation(automation(
            "auto_saved",
            periodic(),
            NOW - 1,
            saved_target("agent_saved"),
        ))
        .await
        .unwrap();
    let scheduler = real_scheduler(service, Arc::clone(&store), workspace.path(), 5);

    scheduler.run_once(NOW).await.expect("tick");

    let invocation = &invocations(&store, "auto_saved").await[0];
    assert_eq!(invocation.status, InvocationStatus::Failed);
    assert_eq!(
        invocation.error.as_ref().unwrap().code,
        "agent_config_unsupported"
    );
    assert_eq!(
        stored(&store, "auto_saved").await.status,
        AutomationStatus::Active,
        "an inapplicable agent does not pause the automation"
    );
    assert!(store
        .swarm_get_session(derived_logical_id(invocation).as_str())
        .await
        .expect("session read")
        .is_none());
}

#[tokio::test]
async fn an_unavailable_registry_releases_the_invocation_for_retry() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let service = real_service(&store);
    store_saved_agent(&store, "agent_saved", "gpt-5", None).await;
    store
        .create_automation(automation(
            "auto_retry",
            periodic(),
            NOW + 3600,
            saved_target("agent_saved"),
        ))
        .await
        .unwrap();
    store
        .create_invocation(queued_invocation("auto_retry", None))
        .await
        .unwrap();
    // The automation exists and the occurrence is queued; only the registry
    // read fails now.
    store.fail_agent_reads();
    let scheduler = real_scheduler(service, Arc::clone(&store), workspace.path(), 5);

    scheduler.run_once(NOW).await.expect("first tick");
    let invocation = &invocations(&store, "auto_retry").await[0];
    assert_eq!(
        invocation.status,
        InvocationStatus::Queued,
        "a registry outage is retryable, not terminal"
    );
    assert_eq!(invocation.attempts, 1);
    assert_eq!(
        stored(&store, "auto_retry").await.status,
        AutomationStatus::Active
    );

    scheduler.run_once(NOW + 1).await.expect("retry tick");
    let invocation = &invocations(&store, "auto_retry").await[0];
    assert_eq!(invocation.status, InvocationStatus::Queued);
    assert_eq!(invocation.attempts, 2);
    assert!(store
        .swarm_get_session(derived_logical_id(invocation).as_str())
        .await
        .expect("session read")
        .is_none());
}

#[tokio::test]
async fn a_retried_invocation_reuses_the_snapshot_and_the_first_input() {
    let workspace = workspace();
    let store = Arc::new(MemorySwarmStore::new());
    let service = real_service(&store);
    store_saved_agent(&store, "agent_saved", "gpt-5", Some("saved instructions")).await;
    store
        .create_automation(automation(
            "auto_retry",
            periodic(),
            NOW + 3600,
            saved_target("agent_saved"),
        ))
        .await
        .unwrap();
    let invocation = queued_invocation("auto_retry", None);
    let logical_id = derived_logical_id(&invocation);
    store.create_invocation(invocation.clone()).await.unwrap();
    let scheduler = real_scheduler(
        Arc::clone(&service),
        Arc::clone(&store),
        workspace.path(),
        5,
    );

    scheduler.run_once(NOW).await.expect("first tick");
    let first = &invocations(&store, "auto_retry").await[0];
    assert_eq!(first.status, InvocationStatus::Completed);
    assert_eq!(first.session_id.as_deref(), Some(logical_id.as_str()));
    wait_idle(&store, logical_id.as_str()).await;
    let snapshot = store
        .swarm_get_session(logical_id.as_str())
        .await
        .expect("session read")
        .expect("the first delivery writes the session");
    assert_eq!(snapshot.agent_id, "agent_saved");
    assert_eq!(snapshot.model.as_deref(), Some("gpt-5"));
    assert_eq!(snapshot.instructions.as_deref(), Some("saved instructions"));

    // Editing the registry must not change the delivered invocation's session.
    store
        .update_agent(
            "agent_saved",
            AgentPatch {
                model: Some("changed-model".to_owned()),
                instructions: UpdateField::Set("changed instructions".to_owned()),
                updated_at: NOW,
                ..AgentPatch::default()
            },
        )
        .await
        .expect("edit the saved agent");
    let targets: Arc<dyn DeliveryTargets> = Arc::new(Arc::clone(&service));
    let automation = stored(&store, "auto_retry").await;
    let retried =
        deliver_invocation(targets.as_ref(), workspace.path(), &automation, &invocation).await;
    assert!(
        matches!(
            retried,
            DeliveryResult::Completed { ref session_id } if session_id == logical_id.as_str()
        ),
        "the retry attaches the same session: {retried:?}"
    );
    let retried_row = store
        .swarm_get_session(logical_id.as_str())
        .await
        .expect("session read")
        .expect("the retried delivery keeps the session");
    assert_eq!(
        retried_row, snapshot,
        "the stored snapshot is authoritative"
    );
    let input_id = crate::domain::input_id::input_id_for_key(
        &logical_id,
        &format!("automation:{}", invocation.id),
    );
    assert!(
        store
            .swarm_get_input(logical_id.as_str(), input_id.as_str())
            .await
            .expect("input read")
            .is_some(),
        "the first-input receipt is reused"
    );
    assert_eq!(
        user_items_with_receipt(&store, logical_id.as_str(), input_id.as_str()).await,
        1,
        "a retry cannot record a second initial user item"
    );

    // A later invocation reads the edited definition into a new session.
    let next = queued_invocation("auto_retry", None);
    let next_logical_id = derived_logical_id(&next);
    store.create_invocation(next).await.unwrap();
    scheduler.run_once(NOW + 1).await.expect("next tick");
    let next_row = store
        .swarm_get_session(next_logical_id.as_str())
        .await
        .expect("session read")
        .expect("the next invocation creates its own session");
    assert_eq!(next_row.agent_id, "agent_saved");
    assert_eq!(next_row.model.as_deref(), Some("changed-model"));
    assert_eq!(
        next_row.instructions.as_deref(),
        Some("changed instructions")
    );
    assert_ne!(
        next_row, snapshot,
        "a new invocation is not the old invocation's session"
    );
}

#[test]
fn only_the_agent_application_matrix_gets_the_stable_code() {
    assert_agent_config_unsupported(agent_failure(SwarmError::unsupported_contract_field(
        "target.agent.service_tier",
        "service_tier_unavailable",
    )));
    // The two constructors disagree on the diagnostic key: contract errors use
    // `param`, tool errors use `field`.
    assert_agent_config_unsupported(agent_failure(SwarmError::unsupported_tool(
        "function",
        "target.agent.tools[0].type",
    )));
    assert_agent_config_unsupported(agent_failure(SwarmError::unsupported_mcp_transport(
        "stdio",
        "target.agent.tools[0].transport.type",
    )));
}

#[test]
fn downstream_422_and_not_found_keep_their_own_codes() {
    let environment = agent_failure(SwarmError::new(
        ErrorKind::Unprocessable,
        ErrorCode::UnsupportedEnvironment,
        "the environment is not executable",
    ));
    match environment {
        DeliveryResult::Failed { error, pause } => {
            assert_eq!(error.code, "unsupported_environment");
            assert!(!pause);
        }
        other => panic!("expected a terminal environment failure, got {other:?}"),
    }

    let downstream = agent_failure(SwarmError::unsupported_contract_field(
        "environment.network",
        "unsupported",
    ));
    match downstream {
        DeliveryResult::Failed { error, .. } => assert_eq!(error.code, "unsupported_contract"),
        other => panic!("expected the original 422 code, got {other:?}"),
    }

    let missing = agent_failure(SwarmError::unknown_saved_agent("agent_missing"));
    match missing {
        DeliveryResult::Failed { error, pause } => {
            assert_eq!(error.code, "unknown_agent");
            assert!(!pause, "a missing saved agent never pauses the automation");
        }
        other => panic!("expected a terminal unknown agent, got {other:?}"),
    }

    let unavailable = agent_failure(SwarmError::registry_unavailable("get_agent"));
    assert!(matches!(unavailable, DeliveryResult::Retry { .. }));
}

#[test]
fn a_busy_target_session_still_skips_as_pending_delivery() {
    let busy = SwarmError::new(
        ErrorKind::Conflict,
        ErrorCode::TurnInProgress,
        "a turn is already running",
    );
    match agent_failure(busy) {
        DeliveryResult::Skipped { reason } => assert_eq!(
            reason,
            SkipReason::PendingDelivery,
            "a busy target session is the official pending_delivery skip"
        ),
        other => panic!("expected a pending_delivery skip without a pause, got {other:?}"),
    }
}
