use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::routing::{post, put};
use axum::{Json, Router};
use base64::Engine as _;
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::actor::service::{AcpSwarmService, ActorServiceConfig};
use crate::domain::{
    EnvironmentKind, EnvironmentRef, ErrorCode, ErrorKind, ItemOrder, LogicalId, SessionState,
    SwarmError,
};
use crate::sandbox::{SandboxClient, SandboxClientConfig};
use crate::service::{CreateSessionCommand, SessionCommands, UpdateField};
use crate::store::{MemorySwarmStore, SwarmBindingRow, SwarmSessionRow, SwarmStore};

const WORKSPACE_HEADER: &str = "x-peri-sandbox-workspace";

#[derive(Default)]
struct BridgeCalls {
    reservations: Mutex<Vec<String>>,
    deletes: Mutex<Vec<Uri>>,
    stops: Mutex<Vec<Uri>>,
    /// Cleared by tests that need a confirmed stop; the default keeps every
    /// release failing so cleanup paths cannot claim success silently.
    stop_ok: Mutex<bool>,
}

fn sandbox_id(environment: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("peri-sandbox-session:{environment}"));
    let hex: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sbx_{hex}")
}

fn view(id: &str, state: &str, has_started: bool, host: Option<&str>) -> Value {
    let mcp_url = (state == "ready").then(|| {
        format!(
            "http://{}/v1/sandboxes/{id}/mcp",
            host.unwrap_or("127.0.0.1")
        )
    });
    json!({
        "sandbox_id": id,
        "profile": "default",
        "source": "peri-swarm",
        "state": state,
        "has_started": has_started,
        "mcp_url": mcp_url,
    })
}

fn workspace_headers(id: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let path = format!("/sandbox/{id}/workspace");
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(path.as_bytes());
    headers.insert(
        WORKSPACE_HEADER,
        HeaderValue::from_str(&encoded).expect("workspace header"),
    );
    headers
}

async fn reserve(
    State(calls): State<Arc<BridgeCalls>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> (StatusCode, HeaderMap, Json<Value>) {
    assert_eq!(body["profile"], json!("default"));
    calls.reservations.lock().push(id.clone());
    (
        StatusCode::CREATED,
        workspace_headers(&id),
        Json(view(&id, "stopped", false, None)),
    )
}

async fn start(Path(id): Path<String>, headers: axum::http::HeaderMap) -> (HeaderMap, Json<Value>) {
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    (
        workspace_headers(&id),
        Json(view(&id, "ready", true, host.as_deref())),
    )
}

async fn close(State(calls): State<Arc<BridgeCalls>>, uri: Uri) -> StatusCode {
    calls.stops.lock().push(uri);
    if *calls.stop_ok.lock() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

async fn delete_data(State(calls): State<Arc<BridgeCalls>>, uri: Uri) -> StatusCode {
    calls.deletes.lock().push(uri);
    StatusCode::INTERNAL_SERVER_ERROR
}

async fn start_bridge() -> (SandboxClient, Arc<BridgeCalls>) {
    let calls = Arc::new(BridgeCalls::default());
    let router = Router::new()
        .route("/v1/sandboxes/{id}", put(reserve).delete(delete_data))
        .route("/v1/sandboxes/{id}/start", post(start))
        .route("/v1/sandboxes/{id}/stop", post(close))
        .with_state(Arc::clone(&calls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = SandboxClient::new(SandboxClientConfig {
        base_url: format!("http://{addr}").parse().unwrap(),
        token: None,
    });
    (client, calls)
}

async fn assert_reservation_cleanup(
    store: &MemorySwarmStore,
    calls: &BridgeCalls,
    delete_data: bool,
) {
    let id = {
        let reservations = calls.reservations.lock();
        assert_eq!(reservations.len(), 1);
        reservations[0].clone()
    };
    // Environment creation compensates by deleting the empty partition;
    // session creation only stops and keeps the workspace.
    if delete_data {
        assert_eq!(
            calls.deletes.lock().as_slice(),
            &[format!("/v1/sandboxes/{id}").parse::<Uri>().unwrap()]
        );
        assert!(calls.stops.lock().is_empty());
    } else {
        assert_eq!(
            calls.stops.lock().as_slice(),
            &[format!("/v1/sandboxes/{id}/stop").parse::<Uri>().unwrap()]
        );
        assert!(calls.deletes.lock().is_empty());
    }
    assert!(store
        .swarm_list_bindings(None, ItemOrder::Asc, 10)
        .await
        .unwrap()
        .is_empty());
}

fn assert_store_error(error: SwarmError, operation: &str) {
    assert_eq!(error.kind(), ErrorKind::BadGateway);
    assert_eq!(error.code(), ErrorCode::UpstreamUnavailable);
    assert_eq!(error.details()["operation"], operation);
}

#[tokio::test]
async fn test_create_environment_cleans_up_a_reservation_after_a_binding_write_failure() {
    let (client, calls) = start_bridge().await;
    let store = MemorySwarmStore::new();
    store.fail_next_binding_write();

    let error = super::create(&store, Some(&client)).await.unwrap_err();

    assert_store_error(error, "put_binding");
    assert_reservation_cleanup(&store, &calls, true).await;
}

#[tokio::test]
async fn test_create_session_keeps_sandbox_when_absence_cannot_prove_the_commit_rolled_back() {
    let (client, calls) = start_bridge().await;
    let store = Arc::new(MemorySwarmStore::new());
    store.fail_next_binding_write();
    let service = AcpSwarmService::new(
        store.clone(),
        ActorServiceConfig {
            sandbox: Some(client),
            ..ActorServiceConfig::cluster_closed()
        },
    );
    let workspace = tempfile::tempdir().unwrap();
    let id = LogicalId::parse("agent-reservation-cleanup").unwrap();

    let error = service
        .create_session(hosted_create_command(&id, workspace.path().to_owned()))
        .await
        .unwrap_err();

    assert_store_error(error, "upsert_session");
    // 复核读走另一条连接、不等进行中的 COMMIT：Ok(None) 不能证明回滚。
    assert!(
        calls.stops.lock().is_empty(),
        "无法证明 COMMIT 回滚时不得关闭沙箱"
    );
    assert!(calls.deletes.lock().is_empty());
    assert!(store
        .swarm_get_session(id.as_str())
        .await
        .unwrap()
        .is_none());
}

fn hosted_create_command(logical_id: &LogicalId, cwd: std::path::PathBuf) -> CreateSessionCommand {
    CreateSessionCommand {
        logical_id: logical_id.clone(),
        cwd,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        metadata: UpdateField::Keep,
        prompt_cache_options: UpdateField::Keep,
        initial_input: None,
        initial_input_id: None,
        saved_agent: None,
        environment: EnvironmentKind::OpenAiHosted,
        environment_id: None,
        vault_ids: crate::vaults::session::VaultIds::Keep,
        vault_allowed_domains: None,
        root_session_id: None,
        defer_initial_turn: false,
    }
}

fn hosted_service(store: &Arc<MemorySwarmStore>, client: SandboxClient) -> AcpSwarmService {
    AcpSwarmService::new(
        store.clone(),
        ActorServiceConfig {
            sandbox: Some(client),
            ..ActorServiceConfig::cluster_closed()
        },
    )
}

fn hosted_row(logical_id: &str, environment_id: &str) -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: logical_id.to_owned(),
        root_session_id: format!("root-{logical_id}"),
        actor_key: format!("agent/{logical_id}"),
        cwd: "/workspace/hosted".to_owned(),
        state: SessionState::Idle,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: crate::domain::SessionAgentAttributes::default(),
        environment: EnvironmentRef {
            kind: EnvironmentKind::OpenAiHosted,
            id: Some(environment_id.to_owned()),
        },
        metadata: std::collections::BTreeMap::new(),
        prompt_cache_options: None,
        created_at: "2026-11-28T00:00:00Z".to_owned(),
        last_activity_at: "2026-11-28T00:00:00Z".to_owned(),
        last_item_seq: 0,
    }
}

fn hosted_binding(environment_id: &str, logical_id: &str) -> SwarmBindingRow {
    SwarmBindingRow {
        logical_env_id: environment_id.to_owned(),
        logical_id: logical_id.to_owned(),
        sandbox_id: "sbx_00000000000000000000000000000000".to_owned(),
        workspace_path: "/sandbox/workspace".to_owned(),
        sandbox_root: "/sandbox".to_owned(),
        settings_profile: None,
        token_file: None,
        last_run_id: None,
        last_used_at: "2026-11-28T00:00:00Z".to_owned(),
    }
}

#[tokio::test]
async fn test_create_session_keeps_sandbox_when_the_hosted_commit_landed_despite_an_error() {
    let (client, calls) = start_bridge().await;
    let store = Arc::new(MemorySwarmStore::new());
    // COMMIT 已落库但响应丢失：行与 binding 都在，错误仍上报。
    store.fail_next_binding_write_after_commit();
    let service = hosted_service(&store, client);
    let workspace = tempfile::tempdir().unwrap();
    let id = LogicalId::parse("agent-commit-unknown").unwrap();

    let error = service
        .create_session(hosted_create_command(&id, workspace.path().to_owned()))
        .await
        .unwrap_err();

    assert_store_error(error, "upsert_session");
    let environment_id = store
        .swarm_get_session(id.as_str())
        .await
        .unwrap()
        .unwrap()
        .environment
        .id
        .expect("已提交的 Creating 行必须引用本次预留的环境");
    assert!(
        store
            .swarm_get_binding(&environment_id)
            .await
            .unwrap()
            .is_some(),
        "已提交的 binding 必须保留"
    );
    assert!(
        calls.stops.lock().is_empty() && calls.deletes.lock().is_empty(),
        "持久化可能已成功时不得关闭沙箱"
    );
}

#[tokio::test]
async fn test_create_session_keeps_sandbox_when_the_recheck_read_fails() {
    let (client, calls) = start_bridge().await;
    let store = Arc::new(MemorySwarmStore::new());
    store.fail_next_binding_write();
    // 首次行查询正常返回 None；写失败后的复核读被注入故障。
    store.fail_session_reads_after(1);
    let service = hosted_service(&store, client);
    let workspace = tempfile::tempdir().unwrap();
    let id = LogicalId::parse("agent-recheck-unreadable").unwrap();

    let error = service
        .create_session(hosted_create_command(&id, workspace.path().to_owned()))
        .await
        .unwrap_err();

    assert_store_error(error, "upsert_session");
    assert!(
        calls.stops.lock().is_empty(),
        "无法确认行不存在时不得关闭沙箱"
    );
    assert!(calls.deletes.lock().is_empty());
    assert!(
        store.swarm_get_session(id.as_str()).await.is_err(),
        "复核读故障是本用例的前提"
    );
}

#[tokio::test]
async fn test_create_session_releases_the_reservation_when_the_visible_row_belongs_to_another_environment(
) {
    let (client, calls) = start_bridge().await;
    let store = Arc::new(MemorySwarmStore::new());
    let id = LogicalId::parse("agent-foreign-row").unwrap();
    // 同一 logicalId 的赢家行引用另一个环境：本次预留没有持久化。
    store.fail_next_binding_write_with_foreign_commit(
        hosted_row(id.as_str(), "env_winner"),
        hosted_binding("env_winner", id.as_str()),
    );
    let service = hosted_service(&store, client);
    let workspace = tempfile::tempdir().unwrap();

    let error = service
        .create_session(hosted_create_command(&id, workspace.path().to_owned()))
        .await
        .unwrap_err();

    assert_store_error(error, "upsert_session");
    let environment_id = calls.reservations.lock()[0].clone();
    assert_eq!(
        calls.stops.lock().as_slice(),
        &[format!("/v1/sandboxes/{environment_id}/stop")
            .parse::<Uri>()
            .unwrap()],
        "行引用其它环境时本次预留必须释放"
    );
    assert!(calls.deletes.lock().is_empty());
    assert_eq!(
        store
            .swarm_get_session(id.as_str())
            .await
            .unwrap()
            .unwrap()
            .environment
            .id
            .as_deref(),
        Some("env_winner")
    );
}

#[tokio::test]
async fn test_create_session_releases_the_reservation_after_a_deterministic_conflict() {
    let (client, calls) = start_bridge().await;
    let store = Arc::new(MemorySwarmStore::new());
    store.fail_next_binding_write_with_conflict();
    let service = hosted_service(&store, client);
    let workspace = tempfile::tempdir().unwrap();
    let id = LogicalId::parse("agent-conflict-reservation").unwrap();

    let error = service
        .create_session(hosted_create_command(&id, workspace.path().to_owned()))
        .await
        .unwrap_err();

    assert_eq!(error.kind(), ErrorKind::Conflict);
    assert_eq!(error.code(), ErrorCode::IdentityConflict);
    let environment_id = calls.reservations.lock()[0].clone();
    assert_eq!(
        calls.stops.lock().as_slice(),
        &[format!("/v1/sandboxes/{environment_id}/stop")
            .parse::<Uri>()
            .unwrap()],
        "确定性回滚必须释放本次预留"
    );
    assert!(calls.deletes.lock().is_empty());
}

#[tokio::test]
async fn test_delete_session_stops_the_sandbox_when_the_binding_is_gone() {
    let (client, calls) = start_bridge().await;
    *calls.stop_ok.lock() = true;
    let store = Arc::new(MemorySwarmStore::new());
    let environment_id = "env_delete_last";
    store
        .swarm_create_hosted_session(
            hosted_row("agent-delete-last", environment_id),
            hosted_binding(environment_id, "agent-delete-last"),
            false,
        )
        .await
        .unwrap();
    let service = hosted_service(&store, client);
    let id = LogicalId::parse("agent-delete-last").unwrap();

    service.delete_session(&id).await.unwrap();

    assert_eq!(
        calls.stops.lock().as_slice(),
        &[format!("/v1/sandboxes/{}/stop", sandbox_id(environment_id))
            .parse::<Uri>()
            .unwrap()]
    );
    assert!(calls.deletes.lock().is_empty());
    assert!(store
        .swarm_get_binding(environment_id)
        .await
        .unwrap()
        .is_none());
}

/// [回归测试] stop 失败不得再以成功收据返回：binding 保留为可重试状态。
#[tokio::test]
async fn test_delete_session_retains_the_environment_when_the_stop_fails() {
    let (client, calls) = start_bridge().await;
    let store = Arc::new(MemorySwarmStore::new());
    let environment_id = "env_delete_pending";
    store
        .swarm_create_hosted_session(
            hosted_row("agent-delete-pending", environment_id),
            hosted_binding(environment_id, "agent-delete-pending"),
            false,
        )
        .await
        .unwrap();
    let service = hosted_service(&store, client);
    let id = LogicalId::parse("agent-delete-pending").unwrap();

    let error = service.delete_session(&id).await.unwrap_err();

    assert_eq!(error.kind(), ErrorKind::Unavailable);
    assert_eq!(error.code(), ErrorCode::SandboxBridgeUnavailable);
    assert_eq!(error.details()["operation"], "delete_session");
    assert_eq!(error.details()["environment_id"], environment_id);
    assert_eq!(error.details()["sandbox_stop"], "pending");
    assert_eq!(
        calls.stops.lock().len(),
        3,
        "the release is attempted a bounded number of times"
    );
    assert!(calls.deletes.lock().is_empty());
    assert!(
        store
            .swarm_get_session(id.as_str())
            .await
            .unwrap()
            .is_none(),
        "the session receipt is already a fact"
    );
    let binding = store
        .swarm_get_binding(environment_id)
        .await
        .unwrap()
        .expect("the environment stays addressable for retry");
    assert_eq!(
        binding.logical_id, "",
        "no session owns the retained environment"
    );
    assert_eq!(
        binding.sandbox_id,
        hosted_binding(environment_id, "").sandbox_id,
        "the identity fields must survive the retry"
    );
}

#[tokio::test]
async fn test_delete_session_keeps_the_sandbox_when_the_binding_moved_to_another_session() {
    let (client, calls) = start_bridge().await;
    let store = Arc::new(MemorySwarmStore::new());
    let environment_id = "env_delete_shared";
    store
        .swarm_create_hosted_session(
            hosted_row("agent-delete-owner", environment_id),
            hosted_binding(environment_id, "agent-delete-owner"),
            false,
        )
        .await
        .unwrap();
    store
        .swarm_upsert_session(hosted_row("agent-delete-survivor", environment_id))
        .await
        .unwrap();
    let service = hosted_service(&store, client);
    let id = LogicalId::parse("agent-delete-owner").unwrap();

    service.delete_session(&id).await.unwrap();

    assert!(
        calls.stops.lock().is_empty() && calls.deletes.lock().is_empty(),
        "改派给存活会话的 binding 仍在使用沙箱"
    );
    assert_eq!(
        store
            .swarm_get_binding(environment_id)
            .await
            .unwrap()
            .unwrap()
            .logical_id,
        "agent-delete-survivor"
    );
}

#[tokio::test]
async fn test_delete_session_keeps_the_sandbox_when_a_same_id_replacement_reoccupied_the_binding() {
    let (client, calls) = start_bridge().await;
    let store = Arc::new(MemorySwarmStore::new());
    let environment_id = "env_delete_replaced";
    let logical_id = "agent-delete-replaced";
    store
        .swarm_create_hosted_session(
            hosted_row(logical_id, environment_id),
            hosted_binding(environment_id, logical_id),
            false,
        )
        .await
        .unwrap();
    // 同 id 替换会话的并发 create 在删除事务提交后才落库（UPSERT 覆盖属主），
    // binding 因此仍以被删 logical_id 出现。
    store.replace_session_after_next_delete(
        hosted_row(logical_id, environment_id),
        hosted_binding(environment_id, logical_id),
    );
    let service = hosted_service(&store, client);
    let id = LogicalId::parse(logical_id).unwrap();

    service.delete_session(&id).await.unwrap();

    assert!(
        calls.stops.lock().is_empty() && calls.deletes.lock().is_empty(),
        "替换会话重新占用的沙箱不得关闭"
    );
    assert_eq!(
        store
            .swarm_get_binding(environment_id)
            .await
            .unwrap()
            .unwrap()
            .logical_id,
        logical_id
    );
    assert!(
        store.swarm_get_session(logical_id).await.unwrap().is_some(),
        "替换会话行必须保留"
    );
}
