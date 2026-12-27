//! Official Agents API environments surface (`POST|GET /v1/agents/environments`).
//!
//! The native sandbox service is a local Axum fixture implementing the contract
//! the gateway consumes: deterministic `sbx_` registration, the
//! `GET /v1/sandboxes/{sandboxId}` observation and the MCP endpoint an attached
//! session's injected `workspace` entry points at. The assertions cover the
//! official response shape, the durable binding (including the empty
//! `logical_id` sentinel), status projection, pagination, attach through a real
//! `AcpSwarmService`, and the two service failure classes.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;
use url::Url;
use uuid::Uuid;

use crate::sandbox_stub::SandboxStub;

use peri_swarm::actor::service::{AcpSwarmService, ActorServiceConfig};
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::domain::{InputState, ItemOrder, SessionsWindow, TurnsWindow};
use peri_swarm::http::{build_router, AppState};
use peri_swarm::sandbox::{SandboxClient, SandboxClientConfig};
use peri_swarm::service::{ProductionSwarmService, SwarmService};
use peri_swarm::store::{
    InputPut, MemorySwarmStore, StoreError, SwarmBindingRow, SwarmInputRow, SwarmItemPage,
    SwarmItemRow, SwarmSessionPatch, SwarmSessionRow, SwarmSessionUpdate, SwarmStore, SwarmTurnRow,
    SwarmTurnUsageRow,
};

const TOKEN: &str = "test-deployment-key";
const OUTER_TOKEN: &str = "outer-sandbox-token";
const UNREACHABLE_MODEL: &str = "http://127.0.0.1:9/v1";

// ── harness ─────────────────────────────────────────────────────────────────

fn settings_json(base_url: &str) -> String {
    json!({
        "config": {
            "active_alias": "sonnet",
            "providers": [{
                "id": "local-stub",
                "type": "openai",
                "apiKey": "test-key-not-a-credential",
                "baseUrl": base_url,
            }],
            "profiles": {
                "sonnet": { "provider": "local-stub", "model": "stub-model" }
            }
        }
    })
    .to_string()
}

fn clear_telemetry_env() {
    for key in [
        "LANGFUSE_PUBLIC_KEY",
        "LANGFUSE_SECRET_KEY",
        "LANGFUSE_HOST",
        "LANGFUSE_BASE_URL",
        "LANGFUSE_USER_ID",
        "LANGFUSE_TRACE_SAMPLING",
    ] {
        std::env::remove_var(key);
    }
}

struct Harness {
    router: Router,
    store: Arc<dyn SwarmStore>,
    workspace: tempfile::TempDir,
    _store_dir: tempfile::TempDir,
}

impl Harness {
    fn new(sandbox_url: Option<&str>) -> Self {
        Self::build(sandbox_url, Arc::new(MemorySwarmStore::new()))
    }

    fn with_store(sandbox_url: Option<&str>, store: Arc<dyn SwarmStore>) -> Self {
        Self::build(sandbox_url, store)
    }

    fn build(sandbox_url: Option<&str>, store: Arc<dyn SwarmStore>) -> Self {
        clear_telemetry_env();
        let workspace = tempfile::tempdir().expect("workspace");
        let store_dir = tempfile::tempdir().expect("store dir");
        let env = HashMap::from([
            (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
            (
                WORKSPACE_ROOT_ENV.to_owned(),
                workspace.path().to_string_lossy().into_owned(),
            ),
        ]);
        let config =
            Arc::new(SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config"));
        let sandbox = sandbox_url.map(|base_url| {
            SandboxClient::new(SandboxClientConfig {
                base_url: Url::parse(base_url).expect("sandbox URL"),
                token: Some(OUTER_TOKEN.to_owned()),
            })
        });
        let service = Arc::new(AcpSwarmService::new(
            store.clone(),
            ActorServiceConfig {
                settings_json: Some(settings_json(UNREACHABLE_MODEL)),
                session_store_path: Some(store_dir.path().join("threads.db")),
                session_store: None,
                machine_id: None,
                workspace_root: None,
                model: None,
                channel_capacity: 256,
                sandbox: sandbox.clone(),
                capability_profile: peri_swarm::actor::DeploymentCapabilityProfile::ClusterClosed,
                vaults: Default::default(),
                artifacts: None,
                internal_base_url: None,
                artifact_mcp_key: None,
            },
        ));
        let served: Arc<dyn SwarmService> = Arc::new(ProductionSwarmService::with_commands(
            store.clone(),
            sandbox,
            service,
        ));
        Self {
            router: build_router(AppState::new(served, config)),
            store,
            workspace,
            _store_dir: store_dir,
        }
    }

    async fn seed_unreachable_environment(&self) -> String {
        let env_id = format!("env_{}", Uuid::now_v7());
        let sandbox = self.workspace.path().join("sandboxes").join("sbx_test");
        let binding = peri_swarm::store::SwarmBindingRow {
            logical_env_id: env_id.clone(),
            logical_id: String::new(),
            sandbox_id: "sbx_0123456789abcdef0123456789abcdef".to_owned(),
            workspace_path: sandbox.join("workspace").to_string_lossy().into_owned(),
            sandbox_root: sandbox.to_string_lossy().into_owned(),
            settings_profile: None,
            token_file: None,
            last_run_id: None,
            last_used_at: "2026-11-28T00:00:00Z".to_owned(),
        };
        self.store
            .swarm_put_binding(binding)
            .await
            .expect("seed binding");
        env_id
    }

    async fn request(&self, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {TOKEN}"))
            .header("openai-beta", "agents=v1");
        let body = match body {
            Some(body) => {
                builder = builder.header("content-type", "application/json");
                axum::body::Body::from(body.to_string())
            }
            None => axum::body::Body::empty(),
        };
        let response = self
            .router
            .clone()
            .oneshot(builder.body(body).expect("request"))
            .await
            .expect("response");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    async fn create_environment(&self, body: Value) -> (StatusCode, Value) {
        self.request(Method::POST, "/v1/agents/environments", Some(body))
            .await
    }

    async fn create_default_environment(&self) -> String {
        let (status, value) = self
            .create_environment(json!({ "environment": { "type": "openai_hosted" } }))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{value}");
        value["id"].as_str().expect("environment id").to_owned()
    }

    async fn create_session(&self, logical_id: &str, body: Value) -> (StatusCode, Value) {
        let mut body = body;
        body["logicalId"] = json!(logical_id);
        body["cwd"] = json!(self.workspace.path().to_string_lossy());
        self.request(Method::POST, "/v1/agents/sessions", Some(body))
            .await
    }

    async fn create_file(&self, environment_id: &str, body: Value) -> (StatusCode, Value) {
        self.request(
            Method::POST,
            &format!("/v1/agents/environments/{environment_id}/files"),
            Some(body),
        )
        .await
    }

    async fn list_files(&self, environment_id: &str, query: &str) -> (StatusCode, Value) {
        self.request(
            Method::GET,
            &format!("/v1/agents/environments/{environment_id}/files{query}"),
            None,
        )
        .await
    }
}

/// A store whose binding upsert reports an error either after committing
/// (`store_then_fail`) or without storing anything.
///
/// `create` must reconcile those two cases with `swarm_get_binding`: the first
/// keeps the reservation and succeeds, the second releases it and returns 503.
struct BindingFaultStore {
    inner: MemorySwarmStore,
    store_then_fail: bool,
}

#[async_trait]
impl SwarmStore for BindingFaultStore {
    async fn swarm_upsert_session(&self, row: SwarmSessionRow) -> Result<(), StoreError> {
        self.inner.swarm_upsert_session(row).await
    }

    async fn swarm_create_hosted_session(
        &self,
        row: SwarmSessionRow,
        binding: SwarmBindingRow,
        require_existing: bool,
    ) -> Result<(), StoreError> {
        self.inner
            .swarm_create_hosted_session(row, binding, require_existing)
            .await
    }

    async fn swarm_get_session(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmSessionRow>, StoreError> {
        self.inner.swarm_get_session(logical_id).await
    }

    async fn swarm_update_session(&self, update: SwarmSessionUpdate) -> Result<(), StoreError> {
        self.inner.swarm_update_session(update).await
    }

    async fn swarm_patch_session(&self, patch: SwarmSessionPatch) -> Result<(), StoreError> {
        self.inner.swarm_patch_session(patch).await
    }

    async fn swarm_list_sessions(
        &self,
        window: &SessionsWindow,
    ) -> Result<Vec<SwarmSessionRow>, StoreError> {
        self.inner.swarm_list_sessions(window).await
    }

    async fn swarm_unsettled_sessions(
        &self,
        after: Option<&str>,
        limit: u32,
    ) -> Result<Vec<SwarmSessionRow>, StoreError> {
        self.inner.swarm_unsettled_sessions(after, limit).await
    }

    async fn swarm_delete_session(&self, logical_id: &str) -> Result<(), StoreError> {
        self.inner.swarm_delete_session(logical_id).await
    }

    async fn swarm_append_item(&self, row: SwarmItemRow) -> Result<(), StoreError> {
        self.inner.swarm_append_item(row).await
    }

    async fn swarm_append_items(
        &self,
        rows: &[SwarmItemRow],
        progress: Option<SwarmSessionUpdate>,
    ) -> Result<(), StoreError> {
        self.inner.swarm_append_items(rows, progress).await
    }

    async fn swarm_items_after(
        &self,
        logical_id: &str,
        after: u64,
        limit: u32,
    ) -> Result<Vec<SwarmItemRow>, StoreError> {
        self.inner.swarm_items_after(logical_id, after, limit).await
    }

    async fn swarm_items_before(
        &self,
        logical_id: &str,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<SwarmItemRow>, StoreError> {
        self.inner
            .swarm_items_before(logical_id, before, limit)
            .await
    }

    async fn swarm_item_page(
        &self,
        logical_id: &str,
        order: ItemOrder,
        after: Option<u64>,
        limit: u32,
    ) -> Result<SwarmItemPage, StoreError> {
        self.inner
            .swarm_item_page(logical_id, order, after, limit)
            .await
    }

    async fn swarm_last_seq(&self, logical_id: &str) -> Result<u64, StoreError> {
        self.inner.swarm_last_seq(logical_id).await
    }

    async fn swarm_get_item(
        &self,
        logical_id: &str,
        item_id: &str,
    ) -> Result<Option<SwarmItemRow>, StoreError> {
        self.inner.swarm_get_item(logical_id, item_id).await
    }

    async fn swarm_put_input(&self, row: SwarmInputRow) -> Result<InputPut, StoreError> {
        self.inner.swarm_put_input(row).await
    }

    async fn swarm_get_input(
        &self,
        logical_id: &str,
        input_id: &str,
    ) -> Result<Option<SwarmInputRow>, StoreError> {
        self.inner.swarm_get_input(logical_id, input_id).await
    }

    async fn swarm_set_input_state(
        &self,
        logical_id: &str,
        input_id: &str,
        state: InputState,
    ) -> Result<bool, StoreError> {
        self.inner
            .swarm_set_input_state(logical_id, input_id, state)
            .await
    }

    async fn swarm_put_binding(&self, row: SwarmBindingRow) -> Result<(), StoreError> {
        if self.store_then_fail {
            self.inner.swarm_put_binding(row).await?;
        }
        Err(StoreError::Unavailable(
            "binding write outcome lost".to_owned(),
        ))
    }

    async fn swarm_get_binding(
        &self,
        logical_env_id: &str,
    ) -> Result<Option<SwarmBindingRow>, StoreError> {
        self.inner.swarm_get_binding(logical_env_id).await
    }

    async fn swarm_environment_in_use(&self, logical_env_id: &str) -> Result<bool, StoreError> {
        self.inner.swarm_environment_in_use(logical_env_id).await
    }

    async fn swarm_delete_binding_if_unreferenced(
        &self,
        logical_env_id: &str,
    ) -> Result<bool, StoreError> {
        self.inner
            .swarm_delete_binding_if_unreferenced(logical_env_id)
            .await
    }

    async fn swarm_list_bindings(
        &self,
        after: Option<&str>,
        order: ItemOrder,
        limit: u32,
    ) -> Result<Vec<SwarmBindingRow>, StoreError> {
        self.inner.swarm_list_bindings(after, order, limit).await
    }

    async fn swarm_upsert_turn(&self, row: SwarmTurnRow) -> Result<(), StoreError> {
        self.inner.swarm_upsert_turn(row).await
    }

    async fn swarm_record_turn_usage(
        &self,
        logical_id: &str,
        turn_id: &str,
        created_at: i64,
        started_at: Option<i64>,
        usage: &serde_json::Value,
    ) -> Result<(), StoreError> {
        self.inner
            .swarm_record_turn_usage(logical_id, turn_id, created_at, started_at, usage)
            .await
    }

    async fn swarm_get_turn(
        &self,
        logical_id: &str,
        turn_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError> {
        self.inner.swarm_get_turn(logical_id, turn_id).await
    }

    async fn swarm_latest_failed_turn(
        &self,
        logical_id: &str,
    ) -> Result<Option<SwarmTurnRow>, StoreError> {
        self.inner.swarm_latest_failed_turn(logical_id).await
    }

    async fn swarm_turn_page(
        &self,
        logical_id: &str,
        window: &TurnsWindow,
    ) -> Result<Vec<SwarmTurnRow>, StoreError> {
        self.inner.swarm_turn_page(logical_id, window).await
    }

    async fn swarm_session_usage_turns(
        &self,
        logical_id: &str,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError> {
        self.inner
            .swarm_session_usage_turns(logical_id, limit)
            .await
    }

    async fn swarm_turn_usage_window(
        &self,
        start_at: i64,
        end_at: i64,
        limit: u32,
    ) -> Result<Vec<SwarmTurnUsageRow>, StoreError> {
        self.inner
            .swarm_turn_usage_window(start_at, end_at, limit)
            .await
    }

    async fn swarm_transition_turns(
        &self,
        logical_id: &str,
        turn_id: Option<&str>,
        transition: peri_swarm::store::TurnTransition,
    ) -> Result<u64, StoreError> {
        self.inner
            .swarm_transition_turns(logical_id, turn_id, transition)
            .await
    }

    async fn swarm_close_open_turns(
        &self,
        logical_id: &str,
        status: peri_swarm::domain::TurnStatus,
        completed_at: i64,
        error: Option<Value>,
    ) -> Result<u64, StoreError> {
        self.inner
            .swarm_close_open_turns(logical_id, status, completed_at, error)
            .await
    }

    async fn swarm_has_open_turn(&self, logical_id: &str) -> Result<bool, StoreError> {
        self.inner.swarm_has_open_turn(logical_id).await
    }
}

fn assert_no_private_fields(value: &Value) {
    match value {
        Value::Object(object) => {
            for (key, nested) in object {
                for private in [
                    "workspacePath",
                    "sandboxId",
                    "runId",
                    "mcpUrl",
                    "workspace_path",
                    "sandbox_id",
                    "logicalEnvId",
                ] {
                    assert_ne!(key, private, "official response leaked {private}: {value}");
                }
                assert_no_private_fields(nested);
            }
        }
        Value::Array(values) => {
            for nested in values {
                assert_no_private_fields(nested);
            }
        }
        _ => {}
    }
}

// ── tests ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn create_environment_returns_the_official_shape_and_persists_the_identity() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));

    let (status, value) = harness
        .create_environment(json!({ "environment": { "type": "openai_hosted" } }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    let environment = &value;
    let env_id = environment["id"].as_str().expect("environment id");
    assert_eq!(environment["object"], json!("agent.environment"));
    assert_eq!(environment["type"], json!("openai_hosted"));
    assert_eq!(environment["status"], json!("pending"));
    assert_eq!(environment["files"], json!([]));
    assert_eq!(environment["plugins"], json!([]));
    assert_eq!(environment["skills"], json!([]));
    assert!(environment.get("error").is_none(), "{environment}");
    assert_no_private_fields(&value);

    let suffix = env_id.strip_prefix("env_").expect("env_ prefix");
    Uuid::parse_str(suffix).expect("environment id is a UUID");

    let reserves = stub.reserves.lock().clone();
    assert_eq!(reserves.len(), 1, "{reserves:?}");
    assert_eq!(
        reserves[0].path,
        format!("/v1/sandboxes/{}", SandboxStub::sandbox_id_for(env_id))
    );
    assert_eq!(reserves[0].body["profile"], json!("default"));
    assert_eq!(
        reserves[0].authorization,
        Some(format!("Bearer {OUTER_TOKEN}"))
    );

    let binding = harness
        .store
        .swarm_get_binding(env_id)
        .await
        .expect("get binding")
        .expect("binding row");
    assert_eq!(binding.logical_id, "");
    assert_eq!(binding.sandbox_id, SandboxStub::sandbox_id_for(env_id));
    assert_eq!(
        binding.workspace_path,
        SandboxStub::workspace_path_for(&binding.sandbox_id)
            .to_string_lossy()
            .into_owned()
    );
    assert_eq!(
        binding.sandbox_root,
        SandboxStub::workspace_path_for(&binding.sandbox_id)
            .parent()
            .expect("parent")
            .to_string_lossy()
            .into_owned()
    );
    assert!(!binding.last_used_at.is_empty());
}

#[tokio::test]
async fn a_committed_binding_survives_a_lost_write_acknowledgement() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let store = Arc::new(BindingFaultStore {
        inner: MemorySwarmStore::new(),
        store_then_fail: true,
    });
    let harness = Harness::with_store(Some(&sandbox_url), store.clone());

    let (status, value) = harness
        .create_environment(json!({ "environment": { "type": "openai_hosted" } }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    let env_id = value["id"].as_str().expect("environment id");
    assert!(
        store
            .inner
            .swarm_get_binding(env_id)
            .await
            .expect("get binding")
            .is_some(),
        "the row committed before the error"
    );
    assert!(
        stub.deletes.lock().is_empty(),
        "a committed binding must keep its reservation"
    );
}

#[tokio::test]
async fn a_binding_that_never_committed_releases_the_reservation() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let store = Arc::new(BindingFaultStore {
        inner: MemorySwarmStore::new(),
        store_then_fail: false,
    });
    let harness = Harness::with_store(Some(&sandbox_url), store.clone());

    let (status, value) = harness
        .create_environment(json!({ "environment": { "type": "openai_hosted" } }))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{value}");
    assert_eq!(value["error"]["code"], json!("upstream_unavailable"));

    let deletes = stub.deletes.lock().clone();
    assert_eq!(deletes.len(), 1, "{deletes:?}");
    let reserved = stub.reserves.lock()[0].path.clone();
    assert!(reserved.starts_with("/v1/sandboxes/sbx_"), "{reserved}");
    assert_eq!(
        deletes[0].path(),
        reserved,
        "must delete the same reservation"
    );
    assert!(
        store
            .inner
            .swarm_list_bindings(None, ItemOrder::Asc, 10)
            .await
            .expect("list bindings")
            .is_empty(),
        "nothing was stored"
    );
}

#[tokio::test]
async fn empty_official_collections_are_no_ops() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));

    let (status, value) = harness
        .create_environment(json!({
            "environment": {
                "type": "openai_hosted",
                "files": [],
                "setup_commands": [],
                "packages": [],
                "network": {},
                "env": {},
                "skills": [],
                "plugins": [],
                "vault_ids": [],
                "capability_directories": [],
                "desktop": {},
                "environment_template_id": null,
                "container_size": null
            }
        }))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    assert_eq!(stub.reserves.lock().len(), 1);
}

#[tokio::test]
async fn populated_official_fields_are_refused_with_the_field_path() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));

    let fields = [
        ("files", json!(["a.txt"])),
        ("setup_commands", json!(["npm install"])),
        ("packages", json!(["ripgrep"])),
        ("network", json!({ "allow": ["example.com"] })),
        ("env", json!({ "KEY": "value" })),
        ("skills", json!([{ "name": "skill" }])),
        ("plugins", json!([{ "name": "plugin" }])),
        ("vault_ids", json!(["vault_1"])),
        ("capability_directories", json!(["/caps"])),
        ("desktop", json!({ "width": 1280 })),
        ("environment_template_id", json!("tpl_1")),
        ("container_size", json!("large")),
    ];
    for (field, value) in fields {
        let (status, body) = harness
            .create_environment(json!({
                "environment": { "type": "openai_hosted", field: value }
            }))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}: {body}");
        assert_eq!(
            body["error"]["code"],
            json!("unsupported_environment_field")
        );
        assert_eq!(
            body["error"]["details"]["param"],
            json!(format!("environment.{field}"))
        );
    }
    assert_eq!(stub.reserves.lock().len(), 0, "no reservation leaked");

    let (status, body) = harness
        .create_environment(json!({
            "environment": { "type": "openai_hosted", "unknown": true }
        }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("unknown_field"));
    assert_eq!(
        body["error"]["details"]["field"],
        json!("environment.unknown")
    );

    let (status, body) = harness
        .create_environment(json!({
            "environment": { "type": "openai_hosted" },
            "extra": true
        }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("unknown_field"));
}

#[tokio::test]
async fn a_self_hosted_environment_is_refused() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));

    let (status, value) = harness
        .create_environment(json!({ "environment": { "type": "self_hosted" } }))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
    assert_eq!(value["error"]["code"], json!("unsupported_environment"));
    assert_eq!(value["error"]["details"]["received"], json!("self_hosted"));
    assert_eq!(stub.reserves.lock().len(), 0);
}

#[tokio::test]
async fn an_unknown_environment_is_404() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, _stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));

    let (status, value) = harness
        .request(Method::GET, "/v1/agents/environments/env_missing", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(value["error"]["code"], json!("unknown_environment"));
    assert_eq!(value["error"]["details"]["received"], json!("env_missing"));
}

#[path = "openai_environments_read_test.rs"]
mod read_tests;

#[tokio::test]
async fn a_prewarmed_environment_attaches_to_a_session() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));

    let env_id = harness.create_default_environment().await;
    let (status, value) = harness
        .create_session(
            "agent-attach",
            json!({
                "environment": {
                    "type": "openai_hosted",
                    "environment_id": env_id
                }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    assert_eq!(value["environment"]["id"], json!(env_id));

    let binding = harness
        .store
        .swarm_get_binding(&env_id)
        .await
        .expect("get binding")
        .expect("binding row");
    assert_eq!(binding.logical_id, "agent-attach");
    assert_eq!(
        stub.reserves.lock().len(),
        1,
        "attach reuses the binding without a new reservation"
    );
}

#[tokio::test]
async fn a_lost_sandbox_environment_is_failed_with_sandbox_not_found() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));

    let env_id = harness.create_default_environment().await;
    stub.lose(&env_id);

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{env_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("failed"));
    assert_eq!(value["error"]["code"], json!("sandbox_not_found"));

    let (status, value) = harness
        .request(Method::GET, "/v1/agents/environments?limit=10", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["data"][0]["status"], json!("failed"));
    assert_eq!(
        value["data"][0]["error"]["code"],
        json!("sandbox_not_found")
    );
}

#[tokio::test]
async fn an_unreachable_sandbox_service_is_503_for_retrieve_list_and_delete() {
    let harness = Harness::new(Some("http://127.0.0.1:9"));
    let env_id = harness.seed_unreachable_environment().await;

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{env_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], json!("sandbox_bridge_unavailable"));

    let (status, value) = harness
        .request(Method::GET, "/v1/agents/environments?limit=10", None)
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], json!("sandbox_bridge_unavailable"));

    let (status, value) = harness
        .request(
            Method::DELETE,
            &format!("/v1/agents/environments/{env_id}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"]["code"], "sandbox_bridge_unavailable");
    assert!(harness
        .store
        .swarm_get_binding(&env_id)
        .await
        .unwrap()
        .is_some());
}

#[path = "openai_environments_delete_test.rs"]
mod delete_tests;

#[tokio::test]
async fn a_started_environment_that_is_no_longer_running_projects_as_suspended() {
    let root = tempfile::tempdir().expect("sandbox root");
    let (sandbox_url, stub) = SandboxStub::start(root.path().to_path_buf()).await;
    let harness = Harness::new(Some(&sandbox_url));

    let never_started = harness.create_default_environment().await;
    let reclaimed = harness.create_default_environment().await;
    // A confirmed exit after a start is `stopped`; the same state without a
    // start is still a reservation the service has never launched.
    stub.set_started(&reclaimed, true);

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{never_started}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"], json!("pending"));

    let (status, value) = harness
        .request(
            Method::GET,
            &format!("/v1/agents/environments/{reclaimed}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value["status"],
        json!("suspended"),
        "启动过且已停止是 suspended，不是「未启动」: {value}"
    );
    assert!(
        value.get("error").is_none(),
        "回收不是失败，不能伪造 error: {value}"
    );
    assert_no_private_fields(&value);
}

#[path = "openai_environments_files_test.rs"]
mod files_tests;
