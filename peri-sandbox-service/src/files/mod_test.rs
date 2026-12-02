//! `GET /v1/sandboxes/{id}/files` 的路由契约：状态码、错误体、`Allow`、query 校验、
//! 冷态与 close 期间的行为。全部用临时目录 + `tower::ServiceExt::oneshot`，不监听端口。

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::Router;
use serde_json::Value;
use tower::ServiceExt;

use crate::admin::{router, AdminState, JSON_CONTENT_TYPE};
use crate::auth::ExpectedToken;
use crate::bindings::{derive_sandbox_id, Binding, BindingsStore};
use crate::errors::ErrorCode;
use crate::lifecycle::worker::WorkerLauncher;
use crate::lifecycle::{Manager, ManagerConfig};
use crate::test_support::FakeLauncher;

use super::cursor::{encode_cursor, FileOrder};
use super::MAX_LIST_LIMIT;

const HOST: &str = "127.0.0.1:8081";
const JSON_HEADERS: &str = JSON_CONTENT_TYPE;

struct Harness {
    _directory: tempfile::TempDir,
    root: PathBuf,
    app: Router,
    manager: Arc<Manager>,
    bindings: Arc<BindingsStore>,
    launcher: Arc<FakeLauncher>,
}

impl Harness {
    fn start(token: Option<&str>) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        let bindings = Arc::new(BindingsStore::load(&root).unwrap());
        let launcher = Arc::new(FakeLauncher::new());
        let manager = Arc::new(
            Manager::new(ManagerConfig {
                root: root.clone(),
                bindings: Arc::clone(&bindings),
                idle_ms: 30 * 60_000,
                launcher: Arc::clone(&launcher) as Arc<dyn WorkerLauncher>,
            })
            .unwrap(),
        );
        let token = token.map(|value| ExpectedToken::new(value).unwrap());
        let state = AdminState::new(Arc::clone(&manager), token, HOST.to_owned());
        Self {
            _directory: directory,
            root,
            app: router(state),
            manager,
            bindings,
            launcher,
        }
    }

    async fn send(
        &self,
        method: Method,
        uri: &str,
        body: Option<&str>,
        authorization: Option<&str>,
    ) -> (StatusCode, HeaderMap, String) {
        let builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, HOST);
        let builder = match authorization {
            Some(value) => builder.header(header::AUTHORIZATION, value),
            None => builder,
        };
        let request = match body {
            Some(body) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_owned()))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        };
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, headers, String::from_utf8(body.to_vec()).unwrap())
    }

    async fn get(&self, uri: &str) -> (StatusCode, HeaderMap, String) {
        self.send(Method::GET, uri, None, None).await
    }

    async fn reserve(&self, logical_env_id: &str) {
        let body = format!(r#"{{"logicalEnvId":"{logical_env_id}","lazy":true}}"#);
        let (status, _, response) = self
            .send(Method::POST, "/v1/sandboxes", Some(&body), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{response}");
    }

    fn workspace(&self, logical_env_id: &str) -> PathBuf {
        self.root
            .join(derive_sandbox_id(logical_env_id))
            .join("workspace")
    }

    fn write(&self, logical_env_id: &str, relative: &str, contents: &str) {
        let path = self.workspace(logical_env_id).join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, contents).unwrap();
    }
}

fn error_of(body: &str) -> (String, String) {
    let value: Value = serde_json::from_str(body).unwrap();
    (
        value["error"]["code"].as_str().unwrap().to_owned(),
        value["error"]["message"].as_str().unwrap().to_owned(),
    )
}

fn assert_error(
    response: (StatusCode, HeaderMap, String),
    status: StatusCode,
    code: &str,
    message: &str,
) {
    let (actual_status, headers, body) = response;
    assert_eq!(actual_status, status, "{body}");
    assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), JSON_HEADERS);
    assert_eq!(error_of(&body), (code.to_owned(), message.to_owned()));
}

fn page_of(body: &str) -> Value {
    serde_json::from_str(body).unwrap()
}

fn paths_of(page: &Value) -> Vec<&str> {
    page["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn files_route_reports_unknown_ids_and_allow_shape() {
    let harness = Harness::start(None);
    assert_error(
        harness.get("/v1/sandboxes/env-missing/files").await,
        StatusCode::NOT_FOUND,
        "sandbox_not_found",
        "sandbox is not running.",
    );

    // POST 由 S5 接管（见 `files/write_test.rs`）；其余方法仍是 405。
    for method in [Method::PUT, Method::DELETE, Method::HEAD] {
        let (status, headers, body) = harness
            .send(
                method.clone(),
                "/v1/sandboxes/env-missing/files",
                None,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method}");
        assert_eq!(headers.get(header::ALLOW).unwrap(), "GET, POST", "{method}");
        assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), JSON_HEADERS);
        // axum 对所有 HEAD 响应剥离 body（显式 HEAD handler 也一样），
        // 与线上的 HEAD 语义一致。
        if method == Method::HEAD {
            assert!(body.is_empty(), "HEAD body: {body}");
        } else {
            assert_eq!(error_of(&body).0, "method_not_allowed");
            assert_eq!(error_of(&body).1, "method not allowed.");
        }
    }

    assert_error(
        harness.get("/v1/sandboxes/%zz/files").await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
        "logicalEnvId is not valid URL encoding.",
    );
    assert_error(
        harness.get("/v1/sandboxes/a%2Fb/files").await,
        StatusCode::BAD_REQUEST,
        "invalid_logical_env_id",
        "logicalEnvId must match [A-Za-z0-9][A-Za-z0-9._-]{0,127}.",
    );
    assert_error(
        harness.get("/v1/sandboxes/env_vlt_abc/files").await,
        StatusCode::FORBIDDEN,
        "vault_route_unavailable",
        "vault environments are only reachable over the private vault socket.",
    );
}

#[tokio::test]
async fn files_route_is_behind_the_bearer_gate() {
    let harness = Harness::start(Some("s3cret"));
    assert_error(
        harness.get("/v1/sandboxes/env-a/files").await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "missing or invalid bearer token.",
    );
    // 鉴权先于方法校验：未带 token 的 PUT 也是 401，而不是 405。
    let (status, _, _) = harness
        .send(Method::PUT, "/v1/sandboxes/env-a/files", None, None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _, body) = harness
        .send(
            Method::GET,
            "/v1/sandboxes/env-a/files",
            None,
            Some("Bearer s3cret"),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_error(
        harness
            .send(
                Method::GET,
                "/v1/sandboxes/env-a/files",
                None,
                Some("Bearer nope"),
            )
            .await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "missing or invalid bearer token.",
    );
}

#[tokio::test]
async fn files_query_validation_uses_bun_messages() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;

    for order in ["ASC", "up", "", "2"] {
        assert_error(
            harness
                .get(&format!("/v1/sandboxes/env-a/files?order={order}"))
                .await,
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "order must be asc or desc.",
        );
    }

    let limit_message = format!("limit must be an integer between 1 and {MAX_LIST_LIMIT}.");
    for limit in ["0", "101", "abc", "-1", "", "1.0", "007x"] {
        assert_error(
            harness
                .get(&format!("/v1/sandboxes/env-a/files?limit={limit}"))
                .await,
            StatusCode::BAD_REQUEST,
            "invalid_request",
            &limit_message,
        );
    }
    // 边界值合法（目录不存在 → 空页）。
    for limit in ["1", "100"] {
        let (status, _, body) = harness
            .get(&format!("/v1/sandboxes/env-a/files?limit={limit}"))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    let cursor_message = "page must be a cursor returned by a previous list.";
    for page in ["!!!", "Zm9v", "eyJ2IjoyfQ"] {
        assert_error(
            harness
                .get(&format!("/v1/sandboxes/env-a/files?page={page}"))
                .await,
            StatusCode::BAD_REQUEST,
            "invalid_request",
            cursor_message,
        );
    }
    // 游标与排序方向绑定：desc 游标配 order=asc 必须拒绝。
    let desc_cursor = encode_cursor(FileOrder::Desc, "/workspace/a.txt");
    assert_error(
        harness
            .get(&format!(
                "/v1/sandboxes/env-a/files?order=asc&page={desc_cursor}"
            ))
            .await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
        cursor_message,
    );

    // 查询参数按 URLSearchParams 语义解码：重复键取第一个。
    let (status, _, body) = harness
        .get("/v1/sandboxes/env-a/files?limit=abc&limit=1")
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn files_path_rules_reject_escapes_reserved_names_and_outputs() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    harness.write("env-a", "keep.txt", "k");
    harness.write("env-a", "file.txt", "f");
    std::os::unix::fs::symlink("file.txt", harness.workspace("env-a").join("link.txt")).unwrap();
    std::os::unix::fs::symlink("dir", harness.workspace("env-a").join("dir-link")).unwrap();
    std::fs::create_dir_all(harness.workspace("env-a").join("dir")).unwrap();

    let invalid_path = "path must be a plain file path under /workspace.";
    for path in [
        "%2Fworkspace%2F..%2Fetc",
        "%2Fworkspace%2Foutputs",
        "%2FWorkspace%2FOUTPUTS",
        "%2Fworkspace%2F.codex",
        "%2Fworkspace%2F.Codex%2Fstate",
        "%2Fworkspace%2F.managed-agents-1",
        "%2Fworkspace%2F",
        "%2Fworkspace%2Fa%2F%2Fb",
        "%2Fworkspace%2Fa%5Cb",
        "%2Fworkspace%2Fa%00b",
        "workspace%2Fa",
    ] {
        assert_error(
            harness
                .get(&format!("/v1/sandboxes/env-a/files?path={path}"))
                .await,
            StatusCode::BAD_REQUEST,
            "invalid_file_path",
            invalid_path,
        );
    }

    for path in [
        "%2Fworkspace%2Ffile.txt",
        "%2Fworkspace%2Flink.txt",
        "%2Fworkspace%2Fdir-link",
    ] {
        assert_error(
            harness
                .get(&format!("/v1/sandboxes/env-a/files?path={path}"))
                .await,
            StatusCode::BAD_REQUEST,
            "invalid_file_path",
            "path must be a directory inside /workspace.",
        );
    }

    // 只有 `/workspace/outputs` 本身被禁止；其子路径是合法过滤目录。
    let (status, _, body) = harness
        .get("/v1/sandboxes/env-a/files?path=%2Fworkspace%2Foutputs%2Fx")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        page_of(&body),
        serde_json::json!({"data": [], "hasMore": false, "next": null})
    );

    harness.write("env-a", "dir/alpha.txt", "a");
    let (status, _, body) = harness
        .get("/v1/sandboxes/env-a/files?path=%2Fworkspace%2Fdir&order=asc")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(paths_of(&page_of(&body)), vec!["/workspace/dir/alpha.txt"]);
}

#[tokio::test]
async fn files_list_orders_limits_and_pages_over_http() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    for name in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"] {
        harness.write("env-a", name, name);
    }

    // 缺省：desc、limit 20。
    let (status, headers, body) = harness.get("/v1/sandboxes/env-a/files").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), JSON_HEADERS);
    let page = page_of(&body);
    assert_eq!(
        paths_of(&page),
        vec![
            "/workspace/e.txt",
            "/workspace/d.txt",
            "/workspace/c.txt",
            "/workspace/b.txt",
            "/workspace/a.txt",
        ]
    );
    assert_eq!(page["hasMore"], false);
    assert!(page["next"].is_null());

    let (status, _, body) = harness
        .get("/v1/sandboxes/env-a/files?order=asc&limit=2")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first = page_of(&body);
    assert_eq!(
        paths_of(&first),
        vec!["/workspace/a.txt", "/workspace/b.txt"]
    );
    assert_eq!(first["hasMore"], true);
    let next = first["next"].as_str().unwrap();
    assert_eq!(next, encode_cursor(FileOrder::Asc, "/workspace/b.txt"));

    let (status, _, body) = harness
        .get(&format!(
            "/v1/sandboxes/env-a/files?order=asc&limit=2&page={next}"
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let second = page_of(&body);
    assert_eq!(
        paths_of(&second),
        vec!["/workspace/c.txt", "/workspace/d.txt"]
    );
    assert_eq!(second["hasMore"], true);

    let third_cursor = second["next"].as_str().unwrap();
    let (status, _, body) = harness
        .get(&format!(
            "/v1/sandboxes/env-a/files?order=asc&limit=2&page={third_cursor}"
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let third = page_of(&body);
    assert_eq!(paths_of(&third), vec!["/workspace/e.txt"]);
    assert_eq!(third["hasMore"], false);
    assert!(third["next"].is_null());
}

#[tokio::test]
async fn reserved_sandbox_lists_without_starting_a_worker() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    let (status, _, body) = harness.get("/v1/sandboxes/env-a/files").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, r#"{"data":[],"hasMore":false,"next":null}"#);
    assert_eq!(harness.launcher.starts(), 0);
    assert!(!harness.workspace("env-a").exists());
}

#[tokio::test]
async fn close_never_recreates_the_workspace_and_stopped_still_lists() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    harness.write("env-a", "keep.txt", "keep");

    let (status, _, body) = harness.get("/v1/sandboxes/env-a/files").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(paths_of(&page_of(&body)), vec!["/workspace/keep.txt"]);

    // 停止但保留数据：绑定变成 stopped，文件仍可列。
    harness.manager.close("env-a", false).await.unwrap();
    let (status, _, body) = harness.get("/v1/sandboxes/env-a/files").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(paths_of(&page_of(&body)), vec!["/workspace/keep.txt"]);

    // close 删除目录的窗口：目录已经不在、绑定还在 → 空页且不重建。
    std::fs::remove_dir_all(harness.workspace("env-a")).unwrap();
    let (status, _, body) = harness.get("/v1/sandboxes/env-a/files").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        page_of(&body),
        serde_json::json!({"data": [], "hasMore": false, "next": null})
    );
    assert!(!harness.workspace("env-a").exists());

    // deleteData 之后连绑定都没了：404。
    harness.manager.close("env-a", true).await.unwrap();
    assert_error(
        harness.get("/v1/sandboxes/env-a/files").await,
        StatusCode::NOT_FOUND,
        "sandbox_not_found",
        "sandbox is not running.",
    );
    assert!(!harness.workspace("env-a").exists());
    assert_eq!(harness.launcher.starts(), 0);
}

#[tokio::test]
async fn bindings_workspace_path_is_never_trusted() {
    let harness = Harness::start(None);
    let elsewhere = harness.root.join("elsewhere").to_str().unwrap().to_owned();
    harness
        .bindings
        .record(
            "env-b",
            Binding {
                sandbox_id: "not-a-sandbox".to_owned(),
                workspace_path: elsewhere.clone(),
                last_run_id: None,
                last_used_at: "2026-12-02T00:00:00.000Z".to_owned(),
            },
        )
        .await
        .unwrap();
    assert_error(
        harness.get("/v1/sandboxes/env-b/files").await,
        StatusCode::CONFLICT,
        "file_conflict",
        "workspace layout is not managed by this bridge.",
    );

    // id 合法但路径被改到别处：同样 409，绝不按绑定路径读取。
    let sandbox_id = derive_sandbox_id("env-c");
    harness
        .bindings
        .record(
            "env-c",
            Binding {
                sandbox_id,
                workspace_path: elsewhere,
                last_run_id: None,
                last_used_at: "2026-12-02T00:00:00.000Z".to_owned(),
            },
        )
        .await
        .unwrap();
    assert_error(
        harness.get("/v1/sandboxes/env-c/files").await,
        StatusCode::CONFLICT,
        "file_conflict",
        "workspace layout is not managed by this bridge.",
    );
}

#[tokio::test]
async fn fifty_thousand_entries_exceed_the_scan_budget() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    let workspace = harness.workspace("env-a");
    std::fs::create_dir_all(&workspace).unwrap();
    for index in 0..50_001 {
        std::fs::File::create(workspace.join(format!("{index:05}.txt"))).unwrap();
    }
    let (status, headers, body) = harness.get("/v1/sandboxes/env-a/files").await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), JSON_HEADERS);
    assert_eq!(
        error_of(&body),
        (
            "file_too_large".to_owned(),
            "list visits more than 50000 entries (operation: list).".to_owned()
        )
    );
}

#[test]
fn file_error_codes_use_the_frozen_statuses() {
    assert_eq!(ErrorCode::InvalidFilePath.status(), StatusCode::BAD_REQUEST);
    assert_eq!(ErrorCode::FileConflict.status(), StatusCode::CONFLICT);
    assert_eq!(ErrorCode::Conflict.status(), StatusCode::CONFLICT);
    assert_eq!(
        ErrorCode::FileTooLarge.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn a_bun_shaped_binding_under_a_symlinked_root_still_serves_the_bridge() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let real_root = directory.path().join("real").join("sandboxes");
    std::fs::create_dir_all(&real_root).unwrap();
    let link = directory.path().join("link");
    symlink(&real_root, &link).unwrap();
    let canonical_root = std::fs::canonicalize(&link).unwrap();
    assert_ne!(canonical_root, link, "the fixture must exercise a symlink");

    let sandbox_id = derive_sandbox_id("env-migrate");
    let workspace = canonical_root.join(&sandbox_id).join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("existing.txt"), "hello").unwrap();
    // Bun `prepareSwarmRoot` 只校验、不 realpath；绑定里存的是输入根（/tmp/link）。
    let bun_workspace = link.join(&sandbox_id).join("workspace");

    let bindings = Arc::new(BindingsStore::load(&canonical_root).unwrap());
    bindings
        .record(
            "env-migrate",
            Binding {
                sandbox_id: sandbox_id.clone(),
                workspace_path: bun_workspace.display().to_string(),
                last_run_id: Some("run_0123456789abcdef01234567".to_owned()),
                last_used_at: "2026-12-02T00:00:00.000Z".to_owned(),
            },
        )
        .await
        .unwrap();
    let manager = Arc::new(
        Manager::new(ManagerConfig {
            root: canonical_root.clone(),
            bindings: Arc::clone(&bindings),
            idle_ms: 30 * 60_000,
            launcher: Arc::new(FakeLauncher::new()) as Arc<dyn WorkerLauncher>,
        })
        .unwrap(),
    );
    let state = AdminState::new(Arc::clone(&manager), None, HOST.to_owned());
    let app = router(state);

    let request = Request::builder()
        .method(Method::GET)
        .uri("/v1/sandboxes/env-migrate")
        .header(header::HOST, HOST)
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let view: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        view["sandbox"]["workspacePath"].as_str().unwrap(),
        bun_workspace.display().to_string(),
        "describe keeps Bun's stored path"
    );

    let request = Request::builder()
        .method(Method::GET)
        .uri("/v1/sandboxes/env-migrate/files")
        .header(header::HOST, HOST)
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert!(
        String::from_utf8_lossy(&body).contains("existing.txt"),
        "list must see the migrated workspace"
    );

    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/sandboxes/env-migrate/files")
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"path":"/workspace/new.txt","data":"aGVsbG8="}"#.to_owned(),
        ))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(std::fs::read(workspace.join("new.txt")).unwrap(), b"hello");

    let stored = std::fs::read_to_string(canonical_root.join("bindings.json")).unwrap();
    assert!(
        stored.contains(&bun_workspace.display().to_string()),
        "migration must not rewrite the binding path"
    );
}
