//! Public registry contract without launching a worker.

#![cfg(unix)]

use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use peri_sandbox::auth::ExpectedToken;
use peri_sandbox::lifecycle::worker::{
    LaunchError, Worker, WorkerFuture, WorkerLauncher, WorkerSpec,
};
use tower::ServiceExt;

const ID: &str = "/v1/sandboxes/sbx_12222222222222222222222222222222";
const TOKEN: &str = "registration-test-token";

#[derive(Debug)]
struct UnexpectedLauncher;

impl WorkerLauncher for UnexpectedLauncher {
    fn start(&self, _: WorkerSpec) -> WorkerFuture<'_, Result<Arc<dyn Worker>, LaunchError>> {
        panic!("cold registry operation started a worker")
    }
}

async fn app(root: &std::path::Path) -> axum::Router {
    peri_sandbox::v1::app(
        root.to_owned(),
        0,
        Arc::new(UnexpectedLauncher),
        true,
        Some(ExpectedToken::new(TOKEN).unwrap()),
        "http://127.0.0.1:8081".to_owned(),
    )
    .await
    .unwrap()
    .0
}

async fn request(
    app: &axum::Router,
    method: Method,
    path: &str,
    body: &'static str,
    authenticated: bool,
) -> Response {
    let mut request = Request::builder().method(method).uri(path);
    if authenticated {
        request = request.header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
    }
    app.clone()
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap()
}

async fn json(response: Response) -> serde_json::Value {
    let bytes = to_bytes(response.into_body(), 16384).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn preserves_first_registration_across_restart_and_retires_the_id() {
    let root = tempfile::tempdir().unwrap();
    let router = app(root.path()).await;
    let unauthenticated = request(&router, Method::GET, ID, "", false).await;
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
    let first = request(
        &router,
        Method::PUT,
        ID,
        r#"{"profile":"default","source":"first"}"#,
        true,
    )
    .await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let first = json(first).await;
    assert_eq!(first["state"], "stopped");
    assert_eq!(first["has_started"], false);
    assert!(first["mcp_url"].is_null());
    assert!(first.get("run_id").is_none());
    drop(router);

    let router = app(root.path()).await;
    let retry = request(
        &router,
        Method::PUT,
        ID,
        r#"{"profile":"default","source":"retry"}"#,
        true,
    )
    .await;
    assert_eq!(retry.status(), StatusCode::OK);
    assert_eq!(json(retry).await, first);

    for _ in 0..2 {
        assert_eq!(
            request(&router, Method::DELETE, ID, "", true)
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
    }
    let retry = request(&router, Method::PUT, ID, r#"{"profile":"default"}"#, true).await;
    assert_eq!(retry.status(), StatusCode::CONFLICT);
    assert_eq!(
        json(retry).await["type"],
        "urn:peri:sandbox:problem:sandbox-id-retired"
    );
}
