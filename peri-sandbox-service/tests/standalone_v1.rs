//! Public registry and workspace files without launching a worker.

#![cfg(unix)]

use std::sync::Arc;

use axum::body::{to_bytes, Body, Bytes};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use peri_sandbox::auth::ExpectedToken;
use peri_sandbox::lifecycle::worker::{
    LaunchError, Worker, WorkerFuture, WorkerLauncher, WorkerSpec,
};
use peri_sandbox::{derive_sandbox_id, Binding, BindingsStore};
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
async fn workspace_files_round_trip_and_page_without_starting_a_worker() {
    let root = tempfile::tempdir().unwrap();
    let router = app(root.path()).await;
    let created = request(&router, Method::PUT, ID, r#"{"profile":"default"}"#, true).await;
    assert_eq!(created.status(), StatusCode::CREATED);

    let list = format!("{ID}/files?prefix=dir&limit=1");
    let unauthorized = request(&router, Method::GET, &list, "", false).await;
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let empty = request(&router, Method::GET, &list, "", true).await;
    assert_eq!(empty.status(), StatusCode::OK);
    assert_eq!(
        json(empty).await,
        serde_json::json!({"items": [], "next_cursor": null})
    );

    let payload = &b"\x00\xffhello"[..];
    for relative in ["dir/b.bin", "outside.bin", "dir/a.bin"] {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri(format!("{ID}/file?path={relative}"))
                    .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                    .header(header::CONTENT_TYPE, "application/octet-stream")
                    .body(Body::from(payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            json(response).await,
            serde_json::json!({"path": relative, "size_bytes": payload.len()})
        );
    }

    let download = request(
        &router,
        Method::GET,
        &format!("{ID}/file?path=dir/a.bin"),
        "",
        true,
    )
    .await;
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(
        download.headers()[header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert_eq!(
        to_bytes(download.into_body(), 32).await.unwrap().as_ref(),
        payload
    );

    let page = request(&router, Method::GET, &list, "", true).await;
    assert_eq!(page.status(), StatusCode::OK);
    let page = json(page).await;
    assert_eq!(page["items"][0]["path"], "dir/a.bin");
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    let cursor = page["next_cursor"].as_str().unwrap();

    let next = request(
        &router,
        Method::GET,
        &format!("{list}&cursor={cursor}"),
        "",
        true,
    )
    .await;
    assert_eq!(next.status(), StatusCode::OK);
    assert_eq!(
        json(next).await,
        serde_json::json!({
            "items": [{"path": "dir/b.bin", "size_bytes": payload.len()}],
            "next_cursor": null
        })
    );

    let wrong_query = request(
        &router,
        Method::GET,
        &format!("{list}&order=desc&cursor={cursor}"),
        "",
        true,
    )
    .await;
    assert_eq!(wrong_query.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json(wrong_query).await["type"],
        "urn:peri:sandbox:problem:invalid-request"
    );

    let stopped = request(&router, Method::GET, ID, "", true).await;
    assert_eq!(stopped.status(), StatusCode::OK);
    assert_eq!(json(stopped).await["has_started"], false);
}

#[tokio::test]
async fn workspace_upload_bounds_declared_and_actual_bytes() {
    let root = tempfile::tempdir().unwrap();
    let router = app(root.path()).await;
    let created = request(&router, Method::PUT, ID, r#"{"profile":"default"}"#, true).await;
    assert_eq!(created.status(), StatusCode::CREATED);

    let max_upload = 8 * 1024 * 1024;
    let unpolled_body = Body::from_stream(futures::stream::poll_fn(
        |_| -> std::task::Poll<Option<Result<Bytes, std::io::Error>>> {
            panic!("a rejected content length must leave the body unread")
        },
    ));
    let upload = || {
        Request::builder()
            .method(Method::PUT)
            .uri(format!("{ID}/file?path=too-large.bin"))
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .header(header::CONTENT_TYPE, "application/octet-stream")
    };
    let declared = upload()
        .header(header::CONTENT_LENGTH, (max_upload + 1).to_string())
        .body(unpolled_body)
        .unwrap();
    let actual = upload().body(Body::from(vec![0; max_upload + 1])).unwrap();
    for request in [declared, actual] {
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(
            json(response).await["type"],
            "urn:peri:sandbox:problem:file-too-large"
        );
    }

    let list = request(&router, Method::GET, &format!("{ID}/files"), "", true).await;
    assert_eq!(list.status(), StatusCode::OK);
    assert_eq!(json(list).await["items"], serde_json::json!([]));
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

#[tokio::test]
async fn imports_existing_workspace_files_and_skips_vault_bindings() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap().join("sandboxes");
    std::fs::create_dir(&root).unwrap();
    let alias = directory.path().join("old-root");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    let id = derive_sandbox_id("env-migrate");
    let workspace = root.join(&id).join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("existing.txt"), b"before import").unwrap();

    let bindings = BindingsStore::load(&root).unwrap();
    let vault_id = derive_sandbox_id("env_vlt_private");
    for (environment, id, run) in [
        (
            "env-migrate",
            &id,
            Some("run_0123456789abcdef01234567".to_owned()),
        ),
        ("env_vlt_private", &vault_id, None),
    ] {
        bindings
            .record(
                environment,
                Binding {
                    sandbox_id: id.clone(),
                    workspace_path: alias
                        .join(id)
                        .join("workspace")
                        .to_str()
                        .unwrap()
                        .to_owned(),
                    last_run_id: run,
                    last_used_at: "2026-12-02T00:00:00Z".to_owned(),
                },
            )
            .await
            .unwrap();
    }
    let before = std::fs::read(bindings.path()).unwrap();

    assert_eq!(
        peri_sandbox::v1::import_bindings(root.clone(), true)
            .await
            .unwrap(),
        1
    );
    assert_eq!(std::fs::read(bindings.path()).unwrap(), before);
    let router = app(&root).await;
    let imported = format!("/v1/sandboxes/{id}");
    let status = request(&router, Method::GET, &imported, "", true).await;
    assert_eq!(status.status(), StatusCode::OK);
    let encoded_workspace = status.headers()[peri_sandbox_protocol::WORKSPACE_HEADER].as_bytes();
    assert_eq!(
        URL_SAFE_NO_PAD.decode(encoded_workspace).unwrap(),
        workspace.to_str().unwrap().as_bytes()
    );
    assert_eq!(json(status).await["has_started"], true);

    let list = request(&router, Method::GET, &format!("{imported}/files"), "", true).await;
    assert_eq!(list.status(), StatusCode::OK);
    assert_eq!(json(list).await["items"][0]["path"], "existing.txt");
    let skipped = request(
        &router,
        Method::GET,
        &format!("/v1/sandboxes/{vault_id}"),
        "",
        true,
    )
    .await;
    assert_eq!(skipped.status(), StatusCode::NOT_FOUND);
}
