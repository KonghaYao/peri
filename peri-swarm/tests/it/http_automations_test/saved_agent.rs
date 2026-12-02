//! Automation `new_session` with a saved Agent over HTTP and one real tick.
//!
//! The automation and the session service share one memory store, so the saved
//! selector is resolved by the production create owner exactly like an
//! interactive `agent_id` create. The tick is driven directly
//! (`scheduler::run_once`) instead of waiting for the process loop.

use std::sync::Arc;

use peri_swarm::config::AutomationsConfig;
use peri_swarm::domain::{ItemKind, LogicalId};
use peri_swarm::scheduler::run_once;
use peri_swarm::service::{InMemorySwarmService, ServiceConfig, SwarmService};

use super::*;

const SAVED_AGENT_KEYS: [&str; 11] = [
    "id",
    "name",
    "model",
    "reasoning",
    "text",
    "service_tier",
    "instructions",
    "tools",
    "multi_agent",
    "compaction",
    "experimental",
];

struct AutomationHarness {
    workspace: TempDir,
    router: Router,
    store: Arc<MemorySwarmStore>,
    service: Arc<dyn SwarmService>,
}

fn harness() -> AutomationHarness {
    let workspace = tempfile::tempdir().expect("workspace");
    let store = Arc::new(MemorySwarmStore::new());
    let concrete_store: Arc<dyn SwarmStore> = store.clone();
    let concrete: Arc<InMemorySwarmService> = Arc::new(InMemorySwarmService::new(
        concrete_store,
        ServiceConfig::default(),
    ));
    let service: Arc<dyn SwarmService> = concrete;
    let registry: Arc<dyn SwarmStore> = store.clone();
    let router = build_router(
        AppState::new(Arc::clone(&service), config(&workspace, None)).with_registry(registry),
    );
    AutomationHarness {
        workspace,
        router,
        store,
        service,
    }
}

async fn saved_agent(harness: &AutomationHarness, name: &str, model: &str) -> String {
    let (status, agent) = send(
        &harness.router,
        Method::POST,
        "/v1/agents",
        Some(&json!({
            "model": model,
            "name": name,
            "instructions": "saved instructions",
            "metadata": {"registry-only": "value"},
        })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{agent}");
    agent["id"].as_str().expect("agent id").to_owned()
}

async fn saved_target_body(agent_id: &str) -> Value {
    let mut body = periodic_body("Saved nightly", new_session_target());
    body["target"] = json!({
        "type": "new_session",
        "agent_id": agent_id,
        "environment": {"type": "none"},
        "input": [user_input("run the nightly job")],
    });
    body
}

async fn trigger_invocation(harness: &AutomationHarness, automation_id: &str) -> String {
    let invocation = trigger(&harness.router, automation_id).await;
    invocation["id"].as_str().expect("invocation id").to_owned()
}

fn derived_logical_id(invocation_id: &str) -> LogicalId {
    LogicalId::derived_from_idempotency_key(&format!("automation-session:{invocation_id}"))
}

/// One tick that cannot fire the periodic schedule: it runs one second before
/// the stored occurrence, so only the manual invocation is due.
async fn tick(harness: &AutomationHarness, automation_id: &str) {
    let row = harness
        .store
        .get_automation(automation_id)
        .await
        .expect("automation read")
        .expect("automation exists");
    let now = row
        .next_run_at
        .expect("an active periodic automation has a next occurrence")
        - 1;
    let concrete: Arc<MemorySwarmStore> = harness.store.clone();
    let store: Arc<dyn SwarmStore> = concrete;
    run_once(
        Arc::clone(&harness.service),
        store,
        harness.workspace.path().to_path_buf(),
        AutomationsConfig::default(),
        now,
    )
    .await
    .expect("scheduler tick");
}

async fn get_session(harness: &AutomationHarness, logical_id: &str) -> Value {
    let (status, session) = send(
        &harness.router,
        Method::GET,
        &format!("/v1/agents/sessions/{logical_id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    session
}

fn assert_saved_projection(
    agent: &Value,
    agent_id: &str,
    name: &str,
    model: &str,
    instructions: &str,
) {
    for key in SAVED_AGENT_KEYS {
        assert!(
            agent.get(key).is_some(),
            "agent projection misses `{key}`: {agent}"
        );
    }
    assert_eq!(agent["id"], json!(agent_id));
    assert_eq!(agent["name"], json!(name));
    assert_eq!(agent["model"], json!(model));
    assert_eq!(agent["instructions"], json!(instructions));
    assert_eq!(agent["tools"], json!([]));
    let serialized = agent.to_string();
    assert!(
        !serialized.contains("registry-only"),
        "registry metadata is not part of the session snapshot: {serialized}"
    );
}

/// The persisted user inputs of one session, in sequence order.
async fn user_inputs(harness: &AutomationHarness, logical_id: &str) -> Vec<Value> {
    harness
        .store
        .swarm_items_after(logical_id, 0, 100)
        .await
        .expect("items")
        .into_iter()
        .filter(|row| row.kind == ItemKind::Message)
        .map(|row| row.payload)
        .filter(|payload| payload.get("role").and_then(Value::as_str) == Some("user"))
        .collect()
}

/// Exactly one accepted initial input: the item carries the receipt id, no
/// second delivery recorded another one.
async fn assert_one_initial_input(harness: &AutomationHarness, logical_id: &str) -> String {
    let inputs = user_inputs(harness, logical_id).await;
    assert_eq!(
        inputs.len(),
        1,
        "a session has one initial input: {inputs:?}"
    );
    assert_eq!(inputs[0]["text"], json!("run the nightly job"));
    let input_id = inputs[0]["inputId"]
        .as_str()
        .expect("the initial item carries its input receipt id")
        .to_owned();
    assert!(harness
        .store
        .swarm_get_input(logical_id, &input_id)
        .await
        .expect("input read")
        .is_some());
    input_id
}

#[tokio::test]
async fn new_session_saved_agent_matches_the_interactive_snapshot() {
    let harness = harness();
    let agent_id = saved_agent(&harness, "automation-name", "saved-model").await;
    let automation_id = create_id(&harness.router, saved_target_body(&agent_id).await).await;
    let invocation_id = trigger_invocation(&harness, &automation_id).await;

    tick(&harness, &automation_id).await;

    let logical_id = derived_logical_id(&invocation_id);
    let session = get_session(&harness, logical_id.as_str()).await;
    assert_saved_projection(
        &session["agent"],
        &agent_id,
        "automation-name",
        "saved-model",
        "saved instructions",
    );

    // The interactive create freezes the same row, so both projections must be
    // identical — the automation path adds no source-specific field.
    let (status, interactive) = send(
        &harness.router,
        Method::POST,
        "/v1/agents/sessions",
        Some(&json!({ "logicalId": "agent-interactive", "agent_id": agent_id })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{interactive}");
    assert_eq!(
        session["agent"], interactive["agent"],
        "the automation session and the interactive session share one projection"
    );

    let (status, page) = send(
        &harness.router,
        Method::GET,
        &format!("/v1/agents/sessions?agent_id={agent_id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let ids: Vec<&str> = page["data"]
        .as_array()
        .expect("page")
        .iter()
        .filter_map(|row| row["id"].as_str())
        .collect();
    assert!(ids.contains(&logical_id.as_str()), "{page}");
    assert!(ids.contains(&"agent-interactive"), "{page}");

    // The first delivery records exactly one user item and one receipt.
    assert_one_initial_input(&harness, logical_id.as_str()).await;
    let (status, invocation) = send(
        &harness.router,
        Method::GET,
        &format!("/v1/agents/automations/{automation_id}/invocations/{invocation_id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{invocation}");
    assert_eq!(invocation["status"], json!("completed"));
    assert_eq!(invocation["session_id"], json!(logical_id.as_str()));
}

#[tokio::test]
async fn a_registry_edit_only_reaches_the_next_invocation() {
    let harness = harness();
    let agent_id = saved_agent(&harness, "before-edit", "saved-model").await;
    let automation_id = create_id(&harness.router, saved_target_body(&agent_id).await).await;
    let first = trigger_invocation(&harness, &automation_id).await;
    tick(&harness, &automation_id).await;
    let first_logical = derived_logical_id(&first);
    let frozen = get_session(&harness, first_logical.as_str()).await;
    assert_saved_projection(
        &frozen["agent"],
        &agent_id,
        "before-edit",
        "saved-model",
        "saved instructions",
    );

    let (status, updated) = send(
        &harness.router,
        Method::POST,
        &format!("/v1/agents/{agent_id}"),
        Some(&json!({
            "model": "edited-model",
            "name": "after-edit",
            "instructions": "edited instructions"
        })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");

    // The delivered session keeps the snapshot: renaming or editing the
    // registry never rewrites an existing session.
    let after_edit = get_session(&harness, first_logical.as_str()).await;
    assert_eq!(after_edit["agent"], frozen["agent"]);

    // A new invocation reads the edited definition into its own session.
    let second = trigger_invocation(&harness, &automation_id).await;
    tick(&harness, &automation_id).await;
    let second_logical = derived_logical_id(&second);
    assert_ne!(first_logical, second_logical);
    let next = get_session(&harness, second_logical.as_str()).await;
    assert_saved_projection(
        &next["agent"],
        &agent_id,
        "after-edit",
        "edited-model",
        "edited instructions",
    );

    let (status, page) = send(
        &harness.router,
        Method::GET,
        &format!("/v1/agents/sessions?agent_id={agent_id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page["data"].as_array().expect("page").len(),
        2,
        "each invocation owns exactly one session row: {page}"
    );

    // The first invocation still carries a single initial user item.
    assert_one_initial_input(&harness, first_logical.as_str()).await;
}

#[tokio::test]
async fn an_agent_edited_into_an_inapplicable_state_fails_without_pausing() {
    let harness = harness();
    let agent_id = saved_agent(&harness, "later-invalid", "saved-model").await;
    let automation_id = create_id(&harness.router, saved_target_body(&agent_id).await).await;
    // The registry accepts every official field; only application rejects it.
    let (status, updated) = send(
        &harness.router,
        Method::POST,
        &format!("/v1/agents/{agent_id}"),
        Some(&json!({
            "multi_agent": {"enabled": true, "max_concurrent_subagents": 2}
        })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");

    let invocation_id = trigger_invocation(&harness, &automation_id).await;
    tick(&harness, &automation_id).await;

    let (status, invocation) = send(
        &harness.router,
        Method::GET,
        &format!("/v1/agents/automations/{automation_id}/invocations/{invocation_id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{invocation}");
    assert_eq!(invocation["status"], json!("failed"));
    assert_eq!(
        invocation["error"]["code"],
        json!("agent_config_unsupported"),
        "{invocation}"
    );
    assert!(harness
        .store
        .swarm_get_session(derived_logical_id(&invocation_id).as_str())
        .await
        .expect("session read")
        .is_none());

    let (status, automation) = send(
        &harness.router,
        Method::GET,
        &format!("/v1/agents/automations/{automation_id}"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{automation}");
    assert_eq!(automation["status"], json!("active"));
    assert_eq!(automation["pause_reason"], Value::Null);
}
