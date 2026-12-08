//! Sticky placement fail-close: dead worker retires the sandbox (no migrate, no 503 loop).

#![cfg(unix)]

use std::{net::SocketAddr, time::Duration};

use axum::body::{to_bytes, Body};
use axum::extract::{Path, Request, State};
use axum::http::{header, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Json, Router};
use peri_sandbox::auth::ExpectedToken;
use peri_sandbox_protocol::WORKSPACE_HEADER;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tower::ServiceExt;

const CONTROLLER_TOKEN: &str = "controller-fail-close-token";
const WORKER_A_TOKEN: &str = "worker-a-fail-close-token";
const WORKER_B_TOKEN: &str = "worker-b-fail-close-token";
const SANDBOX_ID: &str = "sbx_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[derive(Clone)]
struct WorkerState {
    name: &'static str,
    instance: &'static str,
    status_probe: Option<watch::Sender<()>>,
}

async fn worker_node(State(state): State<WorkerState>) -> Response {
    Json(json!({
        "name": state.name,
        "instance": state.instance,
        "mode": "srt",
    }))
    .into_response()
}

async fn worker_sandbox(
    State(state): State<WorkerState>,
    Path(path): Path<String>,
    request: Request,
) -> Response {
    let (id, op) = path.split_once('/').unwrap_or((path.as_str(), ""));
    if request.method() == Method::GET && op.is_empty() {
        if let Some(probe) = &state.status_probe {
            probe.send_replace(());
            probe.closed().await;
        }
    }
    match (request.method(), op) {
        (&Method::PUT, "") => (
            StatusCode::CREATED,
            [(
                WORKSPACE_HEADER,
                axum::http::HeaderValue::from_static("/tmp/worker-workspace"),
            )],
            Json(json!({
                "id": id,
                "state": "stopped",
                "has_started": false,
                "mcp_url": Value::Null,
            })),
        )
            .into_response(),
        (&Method::GET, "") => (
            StatusCode::OK,
            [
                (
                    WORKSPACE_HEADER,
                    axum::http::HeaderValue::from_static("/tmp/worker-workspace"),
                ),
                (
                    "x-peri-sandbox-worker",
                    axum::http::HeaderValue::from_static("cold"),
                ),
            ],
            Json(json!({
                "id": id,
                "state": "stopped",
                "has_started": false,
                "mcp_url": Value::Null,
            })),
        )
            .into_response(),
        (&Method::POST, "start") => (
            StatusCode::OK,
            [(
                WORKSPACE_HEADER,
                axum::http::HeaderValue::from_static("/tmp/worker-workspace"),
            )],
            Json(json!({
                "id": id,
                "state": "ready",
                "has_started": true,
                "mcp_url": format!("http://127.0.0.1/v1/sandboxes/{id}/mcp"),
            })),
        )
            .into_response(),
        (&Method::POST, "mcp") | (&Method::DELETE, "") => StatusCode::NO_CONTENT.into_response(),
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

async fn spawn_worker(
    state: WorkerState,
) -> (SocketAddr, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/internal/v1/node", get(worker_node))
        .route("/healthz", get(|| async { Json(json!({"status":"ok"})) }))
        .route("/v1/sandboxes/{*parts}", any(worker_sandbox))
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
            .unwrap();
    });
    (addr, shutdown_tx, handle)
}

async fn controller_call(app: &Router, method: Method, path: &str, body: &'static str) -> Response {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {CONTROLLER_TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    app.clone().oneshot(request).await.unwrap()
}

async fn response_json(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn open_controller_db(root: &std::path::Path) -> sqlx::SqlitePool {
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&format!(
            "sqlite:{}?mode=rw",
            root.join("controller.sqlite").display()
        ))
        .await
        .unwrap()
}

#[tokio::test]
async fn sticky_placement_survives_mcp_probe_timeout_but_retires_on_lost_worker() {
    let (probe_started, mut probe) = watch::channel(());
    let (addr_a, stop_a, handle_a) = spawn_worker(WorkerState {
        name: "box-a",
        instance: "instance-a",
        status_probe: Some(probe_started),
    })
    .await;
    let (addr_b, _stop_b, _handle_b) = spawn_worker(WorkerState {
        name: "box-b",
        instance: "instance-b",
        status_probe: None,
    })
    .await;

    let root = tempfile::tempdir().unwrap();
    let inventory = root.path().join("nodes.yml");
    std::fs::write(
        &inventory,
        format!(
            "nodes:\n  - id: box-a\n    endpoint: http://{addr_a}/\n    token_env: BOX_A_TOKEN\n  - id: box-b\n    endpoint: http://{addr_b}/\n    token_env: BOX_B_TOKEN\n"
        ),
    )
    .unwrap();
    // Controller reads node tokens once at startup; process-local env is fine for this test.
    std::env::set_var("BOX_A_TOKEN", WORKER_A_TOKEN);
    std::env::set_var("BOX_B_TOKEN", WORKER_B_TOKEN);

    let app = peri_sandbox::v1::cluster::app(
        root.path().to_owned(),
        &inventory,
        Some(ExpectedToken::new(CONTROLLER_TOKEN).unwrap()),
        "http://127.0.0.1:18080".to_owned(),
        false,
    )
    .await
    .unwrap();

    let created = controller_call(
        &app,
        Method::PUT,
        &format!("/v1/sandboxes/{SANDBOX_ID}"),
        r#"{"profile":"default"}"#,
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);

    let database = open_controller_db(root.path()).await;
    let (node, retired): (String, i64) =
        sqlx::query_as("SELECT node, retired FROM placement WHERE id = ?")
            .bind(SANDBOX_ID)
            .fetch_one(&database)
            .await
            .unwrap();
    assert_eq!(node, "box-a");
    assert_eq!(retired, 0);

    // Identification still succeeds while the following status probe stalls.
    let mcp_path = format!("/v1/sandboxes/{SANDBOX_ID}/mcp");
    let failed = controller_call(&app, Method::POST, &mcp_path, "{}");
    tokio::pin!(failed);
    tokio::select! {
        result = probe.changed() => result.unwrap(),
        response = &mut failed => panic!("MCP returned {} before its probe", response.status()),
    }
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(6)).await;
    let failed = failed.await;
    tokio::time::resume();
    assert_eq!(failed.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response_json(failed).await["type"],
        "urn:peri:sandbox:problem:outcome-unknown"
    );
    drop(probe);
    let retry = controller_call(&app, Method::POST, &mcp_path, "{}").await;
    assert_eq!(retry.status(), StatusCode::NO_CONTENT);

    // Sticky worker A dies; B stays healthy — must close, not migrate to B.
    stop_a.send(()).unwrap();
    handle_a.await.unwrap();

    let get = controller_call(
        &app,
        Method::GET,
        &format!("/v1/sandboxes/{SANDBOX_ID}"),
        "",
    )
    .await;
    assert_ne!(
        get.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "sticky down must not keep returning 503"
    );
    assert_ne!(get.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(get.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        response_json(get).await["type"],
        "urn:peri:sandbox:problem:sandbox-not-found"
    );

    let start = controller_call(
        &app,
        Method::POST,
        &format!("/v1/sandboxes/{SANDBOX_ID}/start"),
        "",
    )
    .await;
    assert_ne!(start.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_ne!(start.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(start.status(), StatusCode::CONFLICT);
    assert_eq!(
        response_json(start).await["type"],
        "urn:peri:sandbox:problem:sandbox-id-retired"
    );

    let (node, retired): (String, i64) =
        sqlx::query_as("SELECT node, retired FROM placement WHERE id = ?")
            .bind(SANDBOX_ID)
            .fetch_one(&database)
            .await
            .unwrap();
    assert_eq!(node, "box-a", "must not migrate sticky placement to box-b");
    assert_eq!(retired, 1);

    // Repeat: still closed, still not 503.
    let again = controller_call(
        &app,
        Method::GET,
        &format!("/v1/sandboxes/{SANDBOX_ID}"),
        "",
    )
    .await;
    assert_eq!(again.status(), StatusCode::NOT_FOUND);
    assert_ne!(again.status(), StatusCode::SERVICE_UNAVAILABLE);

    // New id can still place on healthy B (fresh placement, not migration).
    let other = "sbx_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let created_b = controller_call(
        &app,
        Method::PUT,
        &format!("/v1/sandboxes/{other}"),
        r#"{"profile":"default"}"#,
    )
    .await;
    assert_eq!(created_b.status(), StatusCode::CREATED);
    let node_b: String = sqlx::query_scalar("SELECT node FROM placement WHERE id = ?")
        .bind(other)
        .fetch_one(&database)
        .await
        .unwrap();
    assert_eq!(node_b, "box-b");
}
