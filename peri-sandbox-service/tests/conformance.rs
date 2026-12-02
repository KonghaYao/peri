//! S6 HTTP 对照夹具回放：Bun 侧录制的 method/path/headers/normalized JSON 与 Rust
//! 路由逐条 diff。
//!
//! 夹具 `tests/fixtures/http-conformance.json` 由
//! `tests/fixtures/generate-http-conformance.ts` 用 Bun 基线录制（`source` 字段记录
//! Bun 版本与来源），本测试只做回放；基线变化时重跑生成脚本覆盖夹具即可，测试不需要
//! 改动。录制脚本本身受 `PERI_SANDBOX_BUN_RECORD=1` 门控，CI 只跑本测试。
//!
//! 比较规则（写在测试里，不放宽到只比状态码）：
//!
//! - 状态码必须相等；
//! - fixture 列出的每个响应头（小写名）必须存在，值按 ASCII 大小写不敏感比较；
//! - JSON 整体比较，只把四类不稳定值归一化：沙箱根目录的绝对路径 → `<root>`、
//!   请求 origin（`mcpUrl` 的 scheme+host+port）→ `<origin>`、RFC3339 时间戳 →
//!   `<timestamp>`、`run_<24 hex>` → `<runId>`。错误码、message、游标、投影字段名
//!   与取值都不归一化。
//!
//! 生命周期用真实 `Manager` + 假 launcher：任何 worker 启动都会让用例失败，因此
//! reserve/describe/文件桥用例不会偷偷起进程，也不依赖网络端口。

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::Router;
use peri_sandbox::admin::{router, AdminState};
use peri_sandbox::auth::ExpectedToken;
use peri_sandbox::bindings::{derive_sandbox_id, BindingsStore};
use peri_sandbox::lifecycle::worker::{
    LaunchError, Worker, WorkerFuture, WorkerLauncher, WorkerSpec,
};
use peri_sandbox::lifecycle::{Manager, ManagerConfig};
use peri_sandbox::mcp::cold::ColdSnapshot;
use serde::Deserialize;
use serde_json::Value;
use tower::ServiceExt;

const FIXTURE: &str = "tests/fixtures/http-conformance.json";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fixture {
    version: u32,
    source: String,
    fallback_host: String,
    normalization: Normalization,
    stopped_bindings: Vec<StoppedBinding>,
    workspaces: BTreeMap<String, Workspace>,
    cases: Vec<Case>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Normalization {
    root: String,
    origin: String,
    timestamp: String,
    run_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoppedBinding {
    logical_env_id: String,
    run_id: String,
    last_used_at: String,
}

#[derive(Debug, Deserialize)]
struct Workspace {
    files: Vec<FixtureFile>,
}

#[derive(Debug, Deserialize)]
struct FixtureFile {
    path: String,
    contents: String,
}

#[derive(Debug, Deserialize)]
struct Case {
    name: String,
    request: RequestSpec,
    #[serde(default)]
    prepare: Vec<String>,
    #[serde(default)]
    server: ServerSpec,
    response: ResponseSpec,
}

#[derive(Debug, Deserialize)]
struct RequestSpec {
    method: String,
    path: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body: Option<Value>,
}

#[derive(Debug, Default, Deserialize)]
struct ServerSpec {
    #[serde(default)]
    token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ResponseSpec {
    status: u16,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    json: Value,
}

fn fixture() -> Fixture {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(FIXTURE);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("cannot parse {}: {error}", path.display()))
}

/// 归一化上下文；规则与 fixture 的 `normalization` 字段一一对应。
struct Normalizer<'a> {
    root: &'a str,
    origin: &'a str,
    root_placeholder: &'a str,
    origin_placeholder: &'a str,
    timestamp_placeholder: &'a str,
    run_id_placeholder: &'a str,
}

impl<'a> Normalizer<'a> {
    fn new(fixture: &'a Fixture, root: &'a str, origin: &'a str) -> Self {
        Self {
            root,
            origin,
            root_placeholder: &fixture.normalization.root,
            origin_placeholder: &fixture.normalization.origin,
            timestamp_placeholder: &fixture.normalization.timestamp,
            run_id_placeholder: &fixture.normalization.run_id,
        }
    }

    fn value(&self, value: &mut Value) {
        match value {
            Value::String(text) => *text = self.string(text),
            Value::Array(items) => {
                for item in items {
                    self.value(item);
                }
            }
            Value::Object(map) => {
                for item in map.values_mut() {
                    self.value(item);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    fn string(&self, text: &str) -> String {
        let text = text
            .replace(self.root, self.root_placeholder)
            .replace(self.origin, self.origin_placeholder);
        if is_rfc3339_millis(&text) {
            return self.timestamp_placeholder.to_owned();
        }
        if is_run_id(&text) {
            return self.run_id_placeholder.to_owned();
        }
        text
    }
}

/// 服务端时间戳固定为 `YYYY-MM-DDTHH:MM:SS.mmmZ`（`SecondsFormat::Millis`）。
fn is_rfc3339_millis(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 24
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[19] == b'.'
        && bytes[23] == b'Z'
        && bytes.iter().enumerate().all(|(index, byte)| {
            matches!(index, 4 | 7 | 10 | 13 | 16 | 19 | 23) || byte.is_ascii_digit()
        })
}

fn is_run_id(value: &str) -> bool {
    value.len() == 28
        && value.starts_with("run_")
        && value[4..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// 任何 worker 启动都让用例失败：夹具用例不得偷偷起进程。
#[derive(Debug)]
struct NeverLauncher;

impl WorkerLauncher for NeverLauncher {
    fn start(&self, _spec: WorkerSpec) -> WorkerFuture<'_, Result<Arc<dyn Worker>, LaunchError>> {
        Box::pin(async {
            Err(LaunchError::start_failed(
                "conformance must not start a worker",
            ))
        })
    }
}

struct Server {
    router: Router,
    manager: Manager,
    root: PathBuf,
}

fn seed(root: &Path, fixture: &Fixture) -> PathBuf {
    let mut bindings = serde_json::Map::new();
    for binding in &fixture.stopped_bindings {
        let sandbox_id = derive_sandbox_id(&binding.logical_env_id);
        let workspace = root.join(&sandbox_id).join("workspace");
        bindings.insert(
            binding.logical_env_id.clone(),
            serde_json::json!({
                "sandboxId": sandbox_id,
                "workspacePath": workspace.display().to_string(),
                "lastRunId": binding.run_id,
                "lastUsedAt": binding.last_used_at,
            }),
        );
    }
    let document = serde_json::json!({ "version": 1, "bindings": bindings });
    let path = root.join("bindings.json");
    std::fs::write(&path, serde_json::to_vec_pretty(&document).unwrap()).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    path
}

fn server(directory: &tempfile::TempDir, fixture: &Fixture, case: &Case) -> Server {
    let root = directory.path().join("sandboxes");
    std::fs::create_dir(&root).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let root = std::fs::canonicalize(&root).unwrap();
    seed(&root, fixture);
    let bindings = Arc::new(BindingsStore::load(&root).unwrap());
    let manager = Manager::new(ManagerConfig {
        root: root.clone(),
        bindings,
        idle_ms: 0,
        launcher: Arc::new(NeverLauncher),
    })
    .unwrap();
    let token = ExpectedToken::from_env_value(case.server.token.as_deref()).unwrap();
    let router = router(AdminState::with_cold_snapshot(
        Arc::new(manager.clone()),
        token,
        fixture.fallback_host.clone(),
        Arc::new(ColdSnapshot::empty()),
    ));
    Server {
        router,
        manager,
        root,
    }
}

async fn prepare(server: &Server, fixture: &Fixture, case: &Case) {
    for step in &case.prepare {
        if let Some(id) = step.strip_prefix("reserve:") {
            server.manager.reserve(id).await.unwrap();
        } else if let Some(id) = step.strip_prefix("tree:") {
            let workspace = server.root.join(derive_sandbox_id(id)).join("workspace");
            std::fs::create_dir_all(&workspace).unwrap();
            let tree = fixture
                .workspaces
                .get(id)
                .unwrap_or_else(|| panic!("{} needs workspaces.{id}", case.name));
            for file in &tree.files {
                let path = workspace.join(&file.path);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).unwrap();
                }
                std::fs::write(path, &file.contents).unwrap();
            }
        } else {
            panic!("unknown prepare step {step:?} in {}", case.name);
        }
    }
}

fn request(spec: &RequestSpec) -> Request<Body> {
    let mut builder = Request::builder()
        .method(Method::from_bytes(spec.method.as_bytes()).unwrap())
        .uri(&spec.path);
    for (name, value) in &spec.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    match &spec.body {
        Some(body) => builder
            .body(Body::from(serde_json::to_vec(body).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

fn header_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

#[tokio::test]
async fn http_fixture_replays_without_diff() {
    let fixture = fixture();
    assert_eq!(fixture.version, 1);
    assert!(
        !fixture.source.is_empty(),
        "fixture must record how it was produced"
    );
    assert!(!fixture.cases.is_empty());

    for case in &fixture.cases {
        let directory = tempfile::tempdir().unwrap();
        let server = server(&directory, &fixture, case);
        prepare(&server, &fixture, case).await;
        let response = server
            .router
            .clone()
            .oneshot(request(&case.request))
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();

        assert_eq!(
            status,
            StatusCode::from_u16(case.response.status).unwrap(),
            "{}: status",
            case.name
        );
        for (name, expected) in &case.response.headers {
            let actual = header_value(&headers, name)
                .unwrap_or_else(|| panic!("{}: missing header {name}: {:?}", case.name, headers));
            assert!(
                actual.eq_ignore_ascii_case(expected),
                "{}: header {name}: expected {expected:?}, got {actual:?}",
                case.name
            );
        }
        let mut actual: Value = serde_json::from_slice(&body).unwrap_or_else(|error| {
            panic!(
                "{}: response is not JSON ({error}): {}",
                case.name,
                String::from_utf8_lossy(&body)
            )
        });
        let root = server.root.display().to_string();
        let origin = format!("http://{}", fixture.fallback_host);
        Normalizer::new(&fixture, &root, &origin).value(&mut actual);
        assert_eq!(
            actual, case.response.json,
            "{}: normalized JSON diff",
            case.name
        );
    }
}

#[test]
fn normalization_rules_are_narrow_and_documented() {
    let fixture = fixture();
    let root = "/tmp/conformance-root";
    let normalizer = Normalizer::new(&fixture, root, "http://127.0.0.1:8081");
    assert_eq!(
        normalizer.string("/tmp/conformance-root/sbx_x/workspace"),
        "<root>/sbx_x/workspace"
    );
    assert_eq!(
        normalizer.string("http://127.0.0.1:8081/sandboxes/env/mcp"),
        "<origin>/sandboxes/env/mcp"
    );
    assert_eq!(normalizer.string("2026-12-02T00:00:00.000Z"), "<timestamp>");
    assert_eq!(normalizer.string("run_0123456789abcdef01234567"), "<runId>");
    // 错误码、message 与其它字符串必须原样保留。
    assert_eq!(normalizer.string("sandbox_not_found"), "sandbox_not_found");
    assert_eq!(
        normalizer.string("sandbox is not running."),
        "sandbox is not running."
    );
    assert_eq!(
        normalizer.string("eyJ2IjoxLCJvIjoiYXNjIiwiYSI6Ii93b3Jrc3BhY2UvYi50eHQifQ"),
        "eyJ2IjoxLCJvIjoiYXNjIiwiYSI6Ii93b3Jrc3BhY2UvYi50eHQifQ"
    );
    assert_eq!(normalizer.string("run_not-hex"), "run_not-hex");
}

#[test]
fn fixture_covers_the_contract_areas() {
    let fixture = fixture();
    let names: Vec<&str> = fixture
        .cases
        .iter()
        .map(|case| case.name.as_str())
        .collect();
    for required in [
        "reserve-lazy",
        "describe-reserved",
        "describe-stopped",
        "write-envelope",
        "files-list-page-1",
        "files-list-page-2",
        "unauthorized",
        "vault-id",
    ] {
        assert!(
            names.contains(&required),
            "missing conformance case {required}"
        );
    }
    // 状态码映射至少覆盖 200/400/401/403/404/405/413。
    let statuses: Vec<u16> = fixture
        .cases
        .iter()
        .map(|case| case.response.status)
        .collect();
    for status in [200, 400, 401, 403, 404, 405, 413] {
        assert!(statuses.contains(&status), "missing status {status}");
    }
}
