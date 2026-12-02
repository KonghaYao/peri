//! `POST /v1/sandboxes/{id}/files` 的路由契约与写入编排：
//! 闸门顺序、错误体、准入、每目标串行、两种删写顺序与超时。
//!
//! 路由用临时目录 + `tower::ServiceExt::oneshot`；屏障与超时用
//! [`write_workspace_file`] 的测试观察点，避免在 HTTP 层注入 15 秒等待。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use axum::body::{to_bytes, Body, Bytes};
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::Router;
use futures::stream;
use serde_json::{json, Value};
use tower::ServiceExt;

use crate::admin::{router, AdminState, JSON_CONTENT_TYPE};
use crate::auth::ExpectedToken;
use crate::bindings::{derive_sandbox_id, Binding, BindingsStore};
use crate::errors::ErrorCode;
use crate::files::bridge::MAX_PENDING_WRITE_REQUESTS;
use crate::files::{MAX_FILE_BYTES, MAX_FILE_REQUEST_BYTES};
use crate::lifecycle::worker::WorkerLauncher;
use crate::lifecycle::{Manager, ManagerConfig};
use crate::test_support::FakeLauncher;

use super::{
    decode_file_data, write_workspace_file, write_workspace_file_admitted, WriteHooks, WriteOptions,
};

const HOST: &str = "127.0.0.1:8081";
const JSON_HEADERS: &str = JSON_CONTENT_TYPE;
const PATH_MESSAGE: &str = "path must be a plain file path under /workspace.";
const BASE64_MESSAGE: &str = "data must be standard base64.";

struct Harness {
    _directory: tempfile::TempDir,
    root: PathBuf,
    app: Router,
    manager: Arc<Manager>,
    bridge: Arc<crate::files::FileBridge>,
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
        let bridge = state.file_bridge();
        Self {
            _directory: directory,
            root,
            app: router(state),
            manager,
            bridge,
            bindings,
            launcher,
        }
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, HeaderMap, String) {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = to_bytes(response.into_body(), 16 << 20).await.unwrap();
        (status, headers, String::from_utf8_lossy(&body).into_owned())
    }

    async fn post_json(
        &self,
        uri: &str,
        body: &str,
        authorization: Option<&str>,
    ) -> (StatusCode, HeaderMap, String) {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri(uri)
            .header(header::HOST, HOST)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(value) = authorization {
            builder = builder.header(header::AUTHORIZATION, value);
        }
        self.send(builder.body(Body::from(body.to_owned())).unwrap())
            .await
    }

    async fn post_file(
        &self,
        logical_env_id: &str,
        path: &str,
        data: &str,
    ) -> (StatusCode, HeaderMap, String) {
        let body = json!({"path": path, "data": data}).to_string();
        self.post_json(&files_uri(logical_env_id), &body, None)
            .await
    }

    async fn reserve(&self, logical_env_id: &str) {
        let body = format!(r#"{{"logicalEnvId":"{logical_env_id}","lazy":true}}"#);
        let (status, _, response) = self.post_json("/v1/sandboxes", &body, None).await;
        assert_eq!(status, StatusCode::OK, "{response}");
    }

    fn workspace(&self, logical_env_id: &str) -> PathBuf {
        self.root
            .join(derive_sandbox_id(logical_env_id))
            .join("workspace")
    }
}

fn files_uri(logical_env_id: &str) -> String {
    format!("/v1/sandboxes/{logical_env_id}/files")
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

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = u32::from(*chunk.get(1).unwrap_or(&0));
        let third = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (first << 16) | (second << 8) | third;
        out.push(char::from(ALPHABET[(triple >> 18) as usize & 0x3f]));
        out.push(char::from(ALPHABET[(triple >> 12) as usize & 0x3f]));
        if chunk.len() > 1 {
            out.push(char::from(ALPHABET[(triple >> 6) as usize & 0x3f]));
        } else {
            out.push('=');
            out.push('=');
            continue;
        }
        if chunk.len() > 2 {
            out.push(char::from(ALPHABET[triple as usize & 0x3f]));
        } else {
            out.push('=');
        }
    }
    out
}

/// 测试用的阻塞闸门：写钩子进入时置位，直到测试释放才返回。
#[derive(Default)]
struct Gate {
    entered: AtomicBool,
    released: Mutex<bool>,
    wake: Condvar,
}

impl Gate {
    fn enter(&self) {
        self.entered.store(true, Ordering::SeqCst);
        let mut released = self.released.lock().unwrap();
        while !*released {
            released = self.wake.wait(released).unwrap();
        }
    }

    fn wait_entered(&self) -> bool {
        self.entered.load(Ordering::SeqCst)
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.wake.notify_all();
    }
}

async fn wait_until(mut predicate: impl FnMut() -> bool) {
    for _ in 0..500 {
        if predicate() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition was not reached");
}

fn no_temporary_files(directory: &PathBuf) -> bool {
    std::fs::read_dir(directory).unwrap().all(|entry| {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        !(name.starts_with(".peri-") && name.ends_with(".tmp"))
    })
}

#[tokio::test]
async fn write_route_returns_the_file_envelope_and_rejects_other_methods() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    let data = base64(b"hello");

    let (status, headers, body) = harness
        .post_file("env-a", "/workspace/dir/a.txt", &data)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), JSON_HEADERS);
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        value,
        json!({"file": {"path": "/workspace/dir/a.txt", "sizeBytes": 5}})
    );
    assert_eq!(
        std::fs::read(harness.workspace("env-a").join("dir/a.txt")).unwrap(),
        b"hello"
    );

    for method in [Method::PUT, Method::DELETE, Method::HEAD] {
        let request = Request::builder()
            .method(method.clone())
            .uri(files_uri("env-a"))
            .header(header::HOST, HOST)
            .body(Body::empty())
            .unwrap();
        let (status, headers, body) = harness.send(request).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method}");
        assert_eq!(headers.get(header::ALLOW).unwrap(), "GET, POST", "{method}");
        if method == Method::HEAD {
            assert!(body.is_empty(), "HEAD body: {body}");
        } else {
            assert_eq!(error_of(&body).0, "method_not_allowed");
        }
    }
}

#[tokio::test]
async fn write_route_validates_the_body_shape() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    let uri = files_uri("env-a");

    assert_error(
        harness.post_json(&uri, "{", None).await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
        "request body must be JSON.",
    );
    assert_error(
        harness.post_json(&uri, "[]", None).await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
        "request body must be a JSON object.",
    );
    assert_error(
        harness.post_json(&uri, "null", None).await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
        "request body must be a JSON object.",
    );
    assert_error(
        harness
            .post_json(&uri, r#"{"path":1,"data":"AA=="}"#, None)
            .await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
        "path and data must be strings.",
    );
    assert_error(
        harness
            .post_json(&uri, r#"{"path":"/workspace/a.txt"}"#, None)
            .await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
        "path and data must be strings.",
    );

    // 空 body 不是 JSON。
    assert_error(
        harness.post_json(&uri, "", None).await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
        "request body must be JSON.",
    );
}

#[tokio::test]
async fn write_route_rejects_invalid_paths_and_base64() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;

    for path in [
        "/workspace",
        "/workspace/",
        "/workspace//a",
        "/workspace/a//b",
        "/workspace/./a",
        "/workspace/a/../b",
        "/workspace/.codex/a",
        "/workspace/.managed-agents-x/a",
        "/workspace/outputs",
        "/WORKSPACE/OUTPUTS",
        "workspace/a",
        "/workspace/a\\b",
        "/elsewhere/a",
    ] {
        assert_error(
            harness.post_file("env-a", path, "AA==").await,
            StatusCode::BAD_REQUEST,
            "invalid_file_path",
            PATH_MESSAGE,
        );
    }

    for data in ["A", "abc", "ab=c", "a*==", "=AAA", "AAA==="] {
        assert_error(
            harness.post_file("env-a", "/workspace/a.txt", data).await,
            StatusCode::BAD_REQUEST,
            "invalid_request",
            BASE64_MESSAGE,
        );
    }

    // 基线只拒绝 `/workspace/outputs` 本身（含 ASCII 大小写折叠），其下文件仍可写。
    let (status, _, body) = harness
        .post_file("env-a", "/workspace/outputs/a.txt", "AA==")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // 合法 base64：空文件与 3 字节边界。
    let (status, _, body) = harness.post_file("env-a", "/workspace/empty.txt", "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        std::fs::read(harness.workspace("env-a").join("empty.txt")).unwrap(),
        b""
    );
    let (status, _, body) = harness
        .post_file("env-a", "/workspace/three.bin", &base64(b"\0\x01\x42"))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        std::fs::read(harness.workspace("env-a").join("three.bin")).unwrap(),
        b"\0\x01\x42"
    );
}

#[tokio::test]
async fn write_route_rejects_a_declared_oversize_body_without_reading_it() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    let polls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&polls);
    let stream = stream::poll_fn(
        move |_context| -> std::task::Poll<Option<Result<Bytes, std::io::Error>>> {
            counted.fetch_add(1, Ordering::SeqCst);
            panic!("a rejected body must never be polled");
        },
    );
    let request = Request::builder()
        .method(Method::POST)
        .uri(files_uri("env-a"))
        .header(header::HOST, HOST)
        .header(
            header::CONTENT_LENGTH,
            HeaderValue::from_str(&(MAX_FILE_REQUEST_BYTES + 1).to_string()).unwrap(),
        )
        .body(Body::from_stream(stream))
        .unwrap();
    let (status, headers, body) = harness.send(request).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), JSON_HEADERS);
    assert_eq!(
        error_of(&body),
        (
            "file_too_large".to_owned(),
            format!("request body exceeds {MAX_FILE_REQUEST_BYTES} bytes."),
        )
    );
    assert_eq!(polls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn write_route_rejects_streamed_bodies_above_the_request_ceiling() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    let mut oversized = vec![b' '; MAX_FILE_REQUEST_BYTES + 1];
    oversized[0] = b'{';
    let request = Request::builder()
        .method(Method::POST)
        .uri(files_uri("env-a"))
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(oversized))
        .unwrap();
    let (status, _, body) = harness.send(request).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(
        error_of(&body),
        (
            "file_too_large".to_owned(),
            format!("request body exceeds {MAX_FILE_REQUEST_BYTES} bytes."),
        )
    );
}

#[tokio::test]
async fn write_route_rejects_decoded_payloads_above_eight_mib() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    // 4 的倍数长度且无 padding：解码大小 = len / 4 * 3 = 8 MiB + 1。
    let data = "A".repeat(4 * (MAX_FILE_BYTES.div_ceil(3)));
    assert!(data.len() < MAX_FILE_REQUEST_BYTES);
    assert_error(
        harness
            .post_file("env-a", "/workspace/big.bin", &data)
            .await,
        StatusCode::PAYLOAD_TOO_LARGE,
        "file_too_large",
        &format!("file exceeds {MAX_FILE_BYTES} decoded bytes."),
    );
}

#[test]
fn base64_decoder_matches_node_semantics() {
    assert_eq!(decode_file_data("").unwrap(), Vec::<u8>::new());
    assert_eq!(decode_file_data("AA==").unwrap(), vec![0]);
    assert_eq!(decode_file_data("AAA=").unwrap(), vec![0, 0]);
    assert_eq!(decode_file_data("AAEC").unwrap(), vec![0, 1, 2]);
    assert_eq!(decode_file_data("YWJj").unwrap(), b"abc");
    // 恰好 8 MiB 允许（4 的倍数长度 + 单个 padding）。
    let mut boundary = "A".repeat(4 * MAX_FILE_BYTES.div_ceil(3) - 1);
    boundary.push('=');
    assert_eq!(decode_file_data(&boundary).unwrap().len(), MAX_FILE_BYTES);
    // padding 之外的 `=`、非法字符与不完整分组都被拒绝。
    for invalid in ["A", "abc", "ab=c", "a*==", "=AAA", "AAA===", "AA=AA"] {
        let error = decode_file_data(invalid).err().unwrap();
        assert_eq!(error.code(), ErrorCode::InvalidRequest, "{invalid}");
        assert_eq!(error.message(), BASE64_MESSAGE);
    }
}

#[tokio::test]
async fn undeclared_bodies_are_billed_and_a_full_admission_is_503() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    harness
        .post_file("env-a", "/workspace/warm.txt", "AA==")
        .await;

    // 5 个未声明请求按 12 MiB 计费 = 60 MiB；路由自己再取一个即超过 64 MiB。
    let mut leases = Vec::new();
    for _ in 0..5 {
        leases.push(harness.bridge.admit(None).unwrap());
    }
    assert_error(
        harness
            .post_file("env-a", "/workspace/blocked.txt", "AA==")
            .await,
        StatusCode::SERVICE_UNAVAILABLE,
        "write_queue_full",
        "too many workspace writes are pending; retry later.",
    );
    drop(leases);

    let (status, _, body) = harness
        .post_file("env-a", "/workspace/allowed.txt", "AA==")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // 64 个未结束请求就占满请求槽。
    let mut leases = Vec::new();
    for _ in 0..MAX_PENDING_WRITE_REQUESTS {
        leases.push(harness.bridge.admit(Some(0)).unwrap());
    }
    assert_error(
        harness
            .post_file("env-a", "/workspace/blocked.txt", "AA==")
            .await,
        StatusCode::SERVICE_UNAVAILABLE,
        "write_queue_full",
        "too many workspace writes are pending; retry later.",
    );
    drop(leases);
    let (status, _, body) = harness
        .post_file("env-a", "/workspace/allowed.txt", "AA==")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn write_route_reports_unknown_vault_and_unauthorized_ids() {
    let harness = Harness::start(None);
    assert_error(
        harness
            .post_file("env-missing", "/workspace/a.txt", "AA==")
            .await,
        StatusCode::NOT_FOUND,
        "sandbox_not_found",
        "sandbox is not running.",
    );
    assert_error(
        harness
            .post_file("env_vlt_abc", "/workspace/a.txt", "AA==")
            .await,
        StatusCode::FORBIDDEN,
        "vault_route_unavailable",
        "vault environments are only reachable over the private vault socket.",
    );
    assert_error(
        harness
            .post_json(
                "/v1/sandboxes/%zz/files",
                r#"{"path":"/workspace/a.txt","data":"AA=="}"#,
                None,
            )
            .await,
        StatusCode::BAD_REQUEST,
        "invalid_request",
        "logicalEnvId is not valid URL encoding.",
    );
    assert_error(
        harness
            .post_json(
                "/v1/sandboxes/a%2Fb/files",
                r#"{"path":"/workspace/a.txt","data":"AA=="}"#,
                None,
            )
            .await,
        StatusCode::BAD_REQUEST,
        "invalid_logical_env_id",
        "logicalEnvId must match [A-Za-z0-9][A-Za-z0-9._-]{0,127}.",
    );

    let guarded = Harness::start(Some("secret"));
    let reserved = guarded
        .post_json(
            "/v1/sandboxes",
            r#"{"logicalEnvId":"env-a","lazy":true}"#,
            Some("Bearer secret"),
        )
        .await;
    assert_eq!(reserved.0, StatusCode::OK, "{}", reserved.2);
    assert_error(
        guarded.post_file("env-a", "/workspace/a.txt", "AA==").await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "missing or invalid bearer token.",
    );
    let authorized = guarded
        .post_json(
            &files_uri("env-a"),
            r#"{"path":"/workspace/a.txt","data":"AA=="}"#,
            Some("Bearer secret"),
        )
        .await;
    assert_eq!(authorized.0, StatusCode::OK, "{}", authorized.2);
}

#[tokio::test]
async fn writes_work_for_reserved_sandboxes_and_never_trust_the_binding_path() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    let (status, _, body) = harness
        .post_file("env-a", "/workspace/deep/nested/a.txt", "AA==")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(harness
        .workspace("env-a")
        .join("deep/nested/a.txt")
        .is_file());
    assert_eq!(
        harness.launcher.starts(),
        0,
        "writing must not start a worker"
    );

    let elsewhere = harness.root.join("elsewhere").to_str().unwrap().to_owned();
    harness
        .bindings
        .record(
            "env-b",
            Binding {
                sandbox_id: derive_sandbox_id("env-b"),
                workspace_path: elsewhere,
                last_run_id: None,
                last_used_at: "2026-12-02T00:00:00.000Z".to_owned(),
            },
        )
        .await
        .unwrap();
    assert_error(
        harness.post_file("env-b", "/workspace/a.txt", "AA==").await,
        StatusCode::CONFLICT,
        "file_conflict",
        "workspace layout is not managed by this bridge.",
    );
    assert!(!harness.workspace("env-b").exists());
}

#[tokio::test]
async fn same_target_writes_serialize_and_the_last_writer_wins() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    let manager = Arc::clone(&harness.manager);
    let bridge = Arc::clone(&harness.bridge);
    let key = format!("{}\u{0}/workspace/hot.txt", derive_sandbox_id("env-a"));

    let gate = Arc::new(Gate::default());
    let first = tokio::spawn({
        let manager = Arc::clone(&manager);
        let bridge = Arc::clone(&bridge);
        let hook_gate = Arc::clone(&gate);
        async move {
            write_workspace_file(
                &manager,
                &bridge,
                "env-a",
                "/workspace/hot.txt",
                "Zmlyc3Q=",
                WriteOptions {
                    timeout: Duration::from_secs(15),
                    hooks: WriteHooks {
                        before_commit: Some(Box::new(move || hook_gate.enter())),
                        ..WriteHooks::default()
                    },
                },
            )
            .await
        }
    });
    wait_until(|| gate.wait_entered()).await;

    let second = tokio::spawn({
        let manager = Arc::clone(&manager);
        let bridge = Arc::clone(&bridge);
        async move {
            write_workspace_file(
                &manager,
                &bridge,
                "env-a",
                "/workspace/hot.txt",
                "c2Vjb25k",
                WriteOptions::default(),
            )
            .await
        }
    });
    wait_until(|| bridge.target_pending(&key) == 2).await;

    // 第二个写必须等第一个结算；否则它会先提交，再被第一个覆盖。
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!second.is_finished(), "same-target writes must serialize");
    gate.release();

    let first = first.await.unwrap().unwrap();
    let second = second.await.unwrap().unwrap();
    assert_eq!(first.path, "/workspace/hot.txt");
    assert_eq!(first.size_bytes, 5);
    assert_eq!(second.size_bytes, 6);
    assert_eq!(
        std::fs::read(harness.workspace("env-a").join("hot.txt")).unwrap(),
        b"second"
    );
    assert_eq!(bridge.target_pending(&key), 0);
}

#[tokio::test]
async fn a_write_that_wins_keeps_delete_waiting_and_times_out_unknown() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    let workspace = harness.workspace("env-a");
    let manager = Arc::clone(&harness.manager);
    let bridge = Arc::clone(&harness.bridge);

    let gate = Arc::new(Gate::default());
    let writing = tokio::spawn({
        let manager = Arc::clone(&manager);
        let bridge = Arc::clone(&bridge);
        let hook_gate = Arc::clone(&gate);
        async move {
            write_workspace_file(
                &manager,
                &bridge,
                "env-a",
                "/workspace/slow.txt",
                "cGF5bG9hZA==",
                WriteOptions {
                    timeout: Duration::from_millis(50),
                    hooks: WriteHooks {
                        before_commit: Some(Box::new(move || hook_gate.enter())),
                        ..WriteHooks::default()
                    },
                },
            )
            .await
        }
    });
    wait_until(|| gate.wait_entered()).await;

    let closing = {
        let manager = Arc::clone(&manager);
        tokio::spawn(async move { manager.close("env-a", true).await })
    };
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        !closing.is_finished(),
        "close must wait for the write lease"
    );
    assert!(workspace.is_dir(), "the write still holds its directory");

    gate.release();
    let error = writing.await.unwrap().err().unwrap();
    assert_eq!(error.code(), ErrorCode::WriteOutcomeUnknown);
    assert_eq!(
        error.message(),
        "confined workspace write timed out; the file may have been committed."
    );

    let outcome = tokio::time::timeout(Duration::from_secs(5), closing)
        .await
        .expect("close resumes after the timed-out write settles")
        .unwrap()
        .unwrap();
    assert!(outcome.deleted_data);
    assert!(!workspace.exists());
    // 只有写任务真正返回（I/O 已放弃）lease 才结算；删除之后目录不得被重建。
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!workspace.exists());
    assert_eq!(harness.launcher.starts(), 0);
}

#[tokio::test]
async fn timed_out_write_removes_its_temporary_file() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    let workspace = harness.workspace("env-a");
    let manager = Arc::clone(&harness.manager);
    let bridge = Arc::clone(&harness.bridge);

    let error = write_workspace_file(
        &manager,
        &bridge,
        "env-a",
        "/workspace/slow.txt",
        "cGF5bG9hZA==",
        WriteOptions {
            timeout: Duration::from_millis(20),
            hooks: WriteHooks {
                before_commit: Some(Box::new(|| {
                    std::thread::sleep(Duration::from_millis(80));
                })),
                ..WriteHooks::default()
            },
        },
    )
    .await
    .err()
    .unwrap();
    assert_eq!(error.code(), ErrorCode::WriteOutcomeUnknown);
    assert!(!workspace.join("slow.txt").exists());
    assert!(no_temporary_files(&workspace));
}

#[tokio::test]
async fn an_aborted_write_keeps_the_delete_barrier_and_admission() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    let workspace = harness.workspace("env-a");
    let manager = Arc::clone(&harness.manager);
    let bridge = Arc::clone(&harness.bridge);
    let gate = Arc::new(Gate::default());
    let admission = bridge.admit(None).unwrap();

    let request = tokio::spawn({
        let manager = Arc::clone(&manager);
        let bridge = Arc::clone(&bridge);
        let hook_gate = Arc::clone(&gate);
        async move {
            write_workspace_file_admitted(
                &manager,
                &bridge,
                "env-a",
                "/workspace/cancelled.txt",
                "cGF5bG9hZA==",
                WriteOptions {
                    timeout: Duration::from_secs(15),
                    hooks: WriteHooks {
                        before_commit: Some(Box::new(move || hook_gate.enter())),
                        ..WriteHooks::default()
                    },
                },
                Some(admission),
            )
            .await
        }
    });
    wait_until(|| gate.wait_entered()).await;

    // 模拟客户端 RST / 上层 abort：只剩 blocked 的阻塞写。
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    assert_eq!(
        bridge.pending_requests(),
        1,
        "aborting the HTTP future must not release the admission slot"
    );

    let closing = {
        let manager = Arc::clone(&manager);
        tokio::spawn(async move { manager.close("env-a", true).await })
    };
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        !closing.is_finished(),
        "close must still wait for the detached blocking write"
    );
    assert!(workspace.is_dir(), "the write still owns its directory");
    assert_eq!(
        bridge.pending_requests(),
        1,
        "the detached write still occupies its admission slot"
    );

    gate.release();
    let outcome = tokio::time::timeout(Duration::from_secs(5), closing)
        .await
        .expect("close resumes after the detached write settles")
        .unwrap()
        .unwrap();
    assert!(outcome.deleted_data);
    assert_eq!(bridge.pending_requests(), 0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !workspace.exists(),
        "a canceled request must not recreate the workspace after delete"
    );
}

#[tokio::test]
async fn a_delete_that_wins_makes_the_later_write_404_without_recreating() {
    let harness = Harness::start(None);
    harness.reserve("env-a").await;
    let workspace = harness.workspace("env-a");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("old.txt"), b"old").unwrap();

    let outcome = harness.manager.close("env-a", true).await.unwrap();
    assert!(outcome.deleted_data);
    assert!(!workspace.exists());

    assert_error(
        harness
            .post_file("env-a", "/workspace/late.txt", "AA==")
            .await,
        StatusCode::NOT_FOUND,
        "sandbox_not_found",
        "sandbox is not running.",
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !workspace.exists(),
        "a lost write must not recreate the workspace"
    );
}
