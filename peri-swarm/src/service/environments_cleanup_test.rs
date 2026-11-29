use std::sync::Arc;

use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::routing::{delete, post};
use axum::{Json, Router};
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::actor::service::{AcpSwarmService, ActorServiceConfig};
use crate::domain::{EnvironmentKind, ErrorCode, ErrorKind, LogicalId, SwarmError};
use crate::sandbox::{BunSandboxClient, SandboxClientConfig};
use crate::service::{CreateSessionCommand, SwarmService, UpdateField};
use crate::store::{MemorySwarmStore, SwarmStore};

#[derive(Default)]
struct BridgeCalls {
    reservations: Mutex<Vec<String>>,
    deletes: Mutex<Vec<Uri>>,
}

async fn reserve(State(calls): State<Arc<BridgeCalls>>, Json(body): Json<Value>) -> Json<Value> {
    let id = body["logicalEnvId"].as_str().unwrap();
    assert_eq!(body["lazy"], true);
    calls.reservations.lock().push(id.to_owned());
    Json(json!({ "sandbox": {
        "logicalEnvId": id,
        "sandboxId": "sbx_00000000000000000000000000000000",
        "workspacePath": "/sandbox/workspace",
        "state": "reserved",
        "runId": null
    } }))
}

async fn close(State(calls): State<Arc<BridgeCalls>>, uri: Uri) -> StatusCode {
    calls.deletes.lock().push(uri);
    StatusCode::INTERNAL_SERVER_ERROR
}

async fn start_bridge() -> (BunSandboxClient, Arc<BridgeCalls>) {
    let calls = Arc::new(BridgeCalls::default());
    let router = Router::new()
        .route("/v1/sandboxes", post(reserve))
        .route("/v1/sandboxes/{id}", delete(close))
        .with_state(Arc::clone(&calls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = BunSandboxClient::new(SandboxClientConfig {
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
    let path = if delete_data {
        format!("/v1/sandboxes/{id}?deleteData=true")
    } else {
        format!("/v1/sandboxes/{id}")
    };
    assert_eq!(
        calls.deletes.lock().as_slice(),
        &[path.parse::<Uri>().unwrap()]
    );
    assert!(store.swarm_get_binding(&id).await.unwrap().is_none());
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
async fn test_create_session_cleans_up_a_reservation_after_the_first_write_fails() {
    let (client, calls) = start_bridge().await;
    let store = Arc::new(MemorySwarmStore::new());
    store.fail_next_binding_write();
    let service = AcpSwarmService::new(
        store.clone(),
        ActorServiceConfig {
            sandbox: Some(client),
            ..ActorServiceConfig::default()
        },
    );
    let workspace = tempfile::tempdir().unwrap();
    let id = LogicalId::parse("agent-reservation-cleanup").unwrap();

    let error = service
        .create_session(CreateSessionCommand {
            logical_id: id.clone(),
            cwd: workspace.path().to_owned(),
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            metadata: UpdateField::Keep,
            prompt_cache_options: UpdateField::Keep,
            initial_input: None,
            environment: EnvironmentKind::OpenAiHosted,
            environment_id: None,
            root_session_id: None,
            defer_initial_turn: false,
        })
        .await
        .unwrap_err();

    assert_store_error(error, "upsert_session");
    assert_reservation_cleanup(&store, &calls, false).await;
    assert!(store
        .swarm_get_session(id.as_str())
        .await
        .unwrap()
        .is_none());
}
