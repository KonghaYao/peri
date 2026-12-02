//! D1：真实 HTTP 路由、Memory 状态库、可注入失败的对象存储和 loopback 桥替身。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use parking_lot::Mutex;
use peri_swarm::actor::service::{AcpSwarmService, ActorServiceConfig};
use peri_swarm::config::{SwarmConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::domain::template_bundle::{EMPTY_SEED_SHA256, MAX_BUNDLE_BYTES, MAX_FILE_BYTES};
use peri_swarm::domain::{ItemOrder, ResourceWindow};
use peri_swarm::http::{build_router, AppState, MAX_BODY_BYTES};
use peri_swarm::objects::{TemplateObjectError as ObjectError, TemplateObjectStore};
use peri_swarm::sandbox::{BunSandboxClient, SandboxClientConfig};
use peri_swarm::store::{EnvironmentApplicationStore, MemorySwarmStore, SwarmStore, TemplateStore};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::sync::Notify;
use tower::ServiceExt as _;
use url::Url;

#[path = "template_application_deployment.rs"]
mod deployment;

const TEMPLATE: &str = "/v1/agents/environments/templates";
const ENVIRONMENT: &str = "/v1/agents/environments";
const REQUEST_FIXTURE_AUTH: &str = "fixture-only";
const BINARY_SEED: &str = "81142ff030a10f9be785c9e8cfc79f09af038788d9986b242dc4e881c2eb2e95";

#[derive(Clone, Copy)]
enum ReadFault {
    Error(ObjectError),
    Truncated,
    WrongDigest,
    TooLarge,
}

#[derive(Default)]
struct Objects {
    bytes: Mutex<HashMap<String, Vec<u8>>>,
    read_fault: Mutex<Option<ReadFault>>,
    reads: AtomicUsize,
    puts: AtomicUsize,
    writes: AtomicUsize,
    deletes: AtomicUsize,
    fail_delete: AtomicBool,
    hold_read: AtomicBool,
    entered: Notify,
    release: Notify,
}

#[async_trait]
impl TemplateObjectStore for Objects {
    async fn put_if_absent(&self, key: &str, bytes: &[u8]) -> Result<(), ObjectError> {
        self.puts.fetch_add(1, Ordering::SeqCst);
        let mut table = self.bytes.lock();
        if let Some(existing) = table.get(key) {
            return if *existing == bytes {
                Ok(())
            } else {
                Err(ObjectError::Corrupt)
            };
        }
        self.writes.fetch_add(1, Ordering::SeqCst);
        table.insert(key.to_owned(), bytes.to_vec());
        Ok(())
    }

    async fn get_bounded(&self, key: &str) -> Result<Vec<u8>, ObjectError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.hold_read.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        let mut stored = self
            .bytes
            .lock()
            .get(key)
            .cloned()
            .ok_or(ObjectError::NotFound)?;
        match *self.read_fault.lock() {
            Some(ReadFault::Error(error)) => return Err(error),
            Some(ReadFault::Truncated) => {
                stored.pop();
            }
            Some(ReadFault::WrongDigest) => stored[0] ^= 1,
            Some(ReadFault::TooLarge) => stored.resize(MAX_BUNDLE_BYTES + 1, 0),
            None => {}
        }
        Ok(stored)
    }

    async fn delete(&self, key: &str) -> Result<(), ObjectError> {
        self.deletes.fetch_add(1, Ordering::SeqCst);
        if self.fail_delete.load(Ordering::SeqCst) {
            return Err(ObjectError::Permission);
        }
        self.bytes.lock().remove(key);
        Ok(())
    }
}

#[derive(Default)]
struct Bridge {
    path: PathBuf,
    ordinary: AtomicUsize,
    calls: Mutex<Vec<(String, Value, usize)>>,
    receipts: Mutex<HashMap<String, Value>>,
    fault: Mutex<Option<&'static str>>,
}

async fn seed(
    State(bridge): State<Arc<Bridge>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    assert!(headers.get("authorization").is_some());
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    bridge
        .calls
        .lock()
        .push((id.clone(), body.clone(), bytes.len()));
    assert_eq!(body["version"], 1);
    let fault = *bridge.fault.lock();
    match fault {
        Some("404") => return StatusCode::NOT_FOUND.into_response(),
        Some("405") => return StatusCode::METHOD_NOT_ALLOWED.into_response(),
        _ => {}
    }
    let mut receipts = bridge.receipts.lock();
    let mut receipt = match body["mode"].as_str().unwrap() {
        "create" => {
            assert_eq!(body.as_object().unwrap().len(), 6);
            let hash = Sha256::digest(format!("peri-sandbox-session:{id}"));
            let hex: String = hash[..16].iter().map(|b| format!("{b:02x}")).collect();
            let sandbox = format!("sbx_{hex}");
            let workspace = bridge.path.join(&sandbox).join("workspace");
            std::fs::create_dir_all(&workspace).unwrap();
            for file in body["files"].as_array().unwrap() {
                let path = workspace.join(
                    file["path"]
                        .as_str()
                        .unwrap()
                        .strip_prefix("/workspace/")
                        .unwrap(),
                );
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(
                    path,
                    STANDARD.decode(file["data"].as_str().unwrap()).unwrap(),
                )
                .unwrap();
            }
            let receipt = json!({"version": 1, "logicalEnvId": id, "sandboxId": sandbox, "workspacePath": workspace,
                "seedSha256": body["seedSha256"], "fileCount": body["fileCount"], "totalBytes": body["totalBytes"]});
            receipts.insert(id, receipt.clone());
            receipt
        }
        "attach" | "abort" => {
            assert_eq!(body.as_object().unwrap().len(), 4);
            let Some(receipt) = receipts.get(&id).cloned() else {
                return StatusCode::NOT_FOUND.into_response();
            };
            assert_eq!(body["sandboxId"], receipt["sandboxId"]);
            assert_eq!(body["seedSha256"], receipt["seedSha256"]);
            if body["mode"] == "abort" {
                receipts.remove(&id);
                return StatusCode::NO_CONTENT.into_response();
            }
            receipt
        }
        _ => panic!("unexpected mode"),
    };
    match fault {
        Some("version") => receipt["version"] = json!(2),
        Some("digest") => receipt["seedSha256"] = json!("f".repeat(64)),
        Some("path") => receipt["workspacePath"] = json!("/wrong/workspace"),
        Some("count") => receipt["fileCount"] = json!(51),
        Some("bytes") => receipt["totalBytes"] = json!(9),
        Some("identity") => receipt["logicalEnvId"] = json!("env_tpl_wrong"),
        _ => {}
    }
    Json(receipt).into_response()
}

async fn observe(State(bridge): State<Arc<Bridge>>, Path(id): Path<String>) -> Response {
    if let Some(receipt) = bridge.receipts.lock().get(&id) {
        return Json(
            json!({"sandbox": {"logicalEnvId": id, "sandboxId": receipt["sandboxId"],
            "workspacePath": receipt["workspacePath"], "state": "reserved", "runId": null}}),
        )
        .into_response();
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({"error":{"code":"sandbox_not_found"}})),
    )
        .into_response()
}

async fn mcp(
    State(bridge): State<Arc<Bridge>>,
    Path(id): Path<String>,
    Json(input): Json<Value>,
) -> Response {
    if input.get("id").is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let server = json!({"name":"seed-fixture", "version":"1.0.0"});
    let result = match input["method"].as_str().unwrap_or_default() {
        "initialize" => {
            json!({"protocolVersion":input["params"]["protocolVersion"], "serverInfo":server,"capabilities":{"tools":{}}})
        }
        "server/discover" => {
            json!({"resultType":"complete","supportedVersions":["2026-07-28"], "serverInfo":server,"capabilities":{"tools":{}},"ttlMs":0,"cacheScope":"private"})
        }
        "tools/list" => {
            json!({"tools":[{"name":"Read","description":"Read fixture bytes","inputSchema":{"type":"object"}}]})
        }
        "tools/call" => {
            let receipts = bridge.receipts.lock();
            let root = receipts[&id]["workspacePath"].as_str().unwrap();
            let bytes = std::fs::read(PathBuf::from(root).join("b.bin")).unwrap();
            json!({"content":[{"type":"text","text":STANDARD.encode(bytes)}]})
        }
        _ => json!({}),
    };
    Json(json!({"jsonrpc":"2.0","id":input["id"],"result":result})).into_response()
}

struct Harness {
    router: Router,
    store: Arc<MemorySwarmStore>,
    objects: Arc<Objects>,
    bridge: Arc<Bridge>,
    client: BunSandboxClient,
    service: Arc<AcpSwarmService>,
    _root: TempDir,
    _http: tokio::task::JoinHandle<()>,
}

impl Harness {
    async fn new(with_objects: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let bridge = Arc::new(Bridge {
            path: root.path().canonicalize().unwrap().join("sandbox"),
            ..Bridge::default()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let bridge_router = Router::new()
            .route("/v1/sandboxes/{id}/seed", post(seed))
            .route(
                "/v1/sandboxes/{id}",
                get(observe).delete(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/v1/sandboxes",
                post(|State(bridge): State<Arc<Bridge>>| async move {
                    bridge.ordinary.fetch_add(1, Ordering::SeqCst);
                    StatusCode::SERVICE_UNAVAILABLE
                }),
            )
            .route("/sandboxes/{id}/mcp", any(mcp))
            .layer(DefaultBodyLimit::max(6 * 1024 * 1024))
            .with_state(Arc::clone(&bridge));
        let http = tokio::spawn(async move { axum::serve(listener, bridge_router).await.unwrap() });
        let client = BunSandboxClient::new(SandboxClientConfig {
            base_url: url,
            token: Some(REQUEST_FIXTURE_AUTH.into()),
        });
        let store = Arc::new(MemorySwarmStore::new());
        let objects = Arc::new(Objects::default());
        let service = Arc::new(AcpSwarmService::new(
            store.clone(),
            ActorServiceConfig {
                settings_json: Some(super::openai_environments_test::settings_json(
                    "http://127.0.0.1:9/v1",
                )),
                session_store_path: Some(root.path().join("threads.db")),
                session_store: None,
                machine_id: None,
                workspace_root: None,
                model: None,
                channel_capacity: 256,
                sandbox: Some(client.clone()),
                vaults: Default::default(),
            },
        ));
        let config = SwarmConfig::from_env_map(|name| match name {
            API_KEY_ENV => Some(REQUEST_FIXTURE_AUTH.into()),
            WORKSPACE_ROOT_ENV => Some(root.path().to_string_lossy().into_owned()),
            _ => None,
        })
        .unwrap();
        let router = build_router(
            AppState::new(service.clone(), Arc::new(config)).with_registry_and_template_objects(
                store.clone(),
                with_objects.then(|| Arc::clone(&objects) as Arc<dyn TemplateObjectStore>),
            ),
        );
        Self {
            router,
            store,
            objects,
            bridge,
            client,
            service,
            _root: root,
            _http: http,
        }
    }

    async fn create(&self, definition: Value) -> String {
        let (status, value) = send(&self.router, Method::POST, TEMPLATE, Some(definition)).await;
        assert_eq!(status, StatusCode::CREATED);
        value["id"].as_str().unwrap().to_owned()
    }

    async fn apply(&self, template_id: &str) -> (StatusCode, Value) {
        send(
            &self.router,
            Method::POST,
            ENVIRONMENT,
            Some(selection(template_id)),
        )
        .await
    }

    async fn count_bindings(&self) -> usize {
        self.store
            .swarm_list_bindings(None, ItemOrder::Asc, 100)
            .await
            .unwrap()
            .len()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self._http.abort();
    }
}

async fn send(
    router: &Router,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {REQUEST_FIXTURE_AUTH}"))
                .header("content-type", "application/json")
                .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let (head, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_BODY_BYTES).await.unwrap();
    (head.status, serde_json::from_slice(&bytes).unwrap())
}

fn inline(path: &str, data: &str) -> Value {
    json!({"type":"inline","path":path,"data":data})
}
fn selection(id: &str) -> Value {
    json!({"environment":{"type":"openai_hosted","environment_template_id":id}})
}
fn binary_fixture() -> Value {
    json!({"files":[inline("/workspace/b.bin", "AAH/"), inline("/workspace/a.txt", "aGVsbG8=")]})
}
fn template_url(id: &str) -> String {
    format!("{TEMPLATE}/{id}")
}

#[tokio::test]
async fn template_crud_is_idempotent_and_reads_only_safe_metadata() {
    let h = Harness::new(true).await;
    let id = h.create(binary_fixture()).await;
    let url = template_url(&id);
    let original = h.store.get_template(&id).await.unwrap().unwrap();
    assert_eq!(original.artifact.seed_sha256, BINARY_SEED);
    let expected = json!([{"type":"inline","path":"/workspace/a.txt","size_bytes":5},{"type":"inline","path":"/workspace/b.bin","size_bytes":3}]);
    let (status, fetched) = send(&h.router, Method::GET, &url, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["files"], expected);
    assert!(!fetched.to_string().contains("AAH/"));
    assert!(!fetched.to_string().contains(BINARY_SEED));
    let (_, listed) = send(&h.router, Method::GET, TEMPLATE, None).await;
    assert_eq!(listed["data"][0]["files"], expected);
    assert_eq!(h.objects.reads.load(Ordering::SeqCst), 0);

    let (status, metadata_only) = send(
        &h.router,
        Method::POST,
        &url,
        Some(json!({"name":"renamed"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(metadata_only["files"], expected);
    assert_eq!(h.objects.puts.load(Ordering::SeqCst), 1);
    assert_eq!(
        send(&h.router, Method::POST, &url, Some(binary_fixture()))
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(h.objects.puts.load(Ordering::SeqCst), 2);
    assert_eq!(h.objects.writes.load(Ordering::SeqCst), 1);
    assert_eq!(h.objects.deletes.load(Ordering::SeqCst), 0);

    let key = original.artifact.blob_key;
    h.objects.bytes.lock().insert(key.clone(), vec![0]);
    let (status, failure) = send(&h.router, Method::POST, &url, Some(binary_fixture())).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(failure["error"]["code"], "template_storage_unavailable");
    assert_eq!(h.objects.bytes.lock().get(&key), Some(&vec![0]));
    assert_eq!(
        h.store
            .get_template(&id)
            .await
            .unwrap()
            .unwrap()
            .artifact
            .blob_key,
        key
    );

    // 前面的故障注入刻意破坏了原对象；随后每次都从有效的非空 bundle 开始。
    h.objects.bytes.lock().remove(&key);
    for empty in [Value::Null, json!([])] {
        let (status, restored) = send(&h.router, Method::POST, &url, Some(binary_fixture())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(restored["files"], expected);
        assert!(h.objects.bytes.lock().contains_key(&key));
        let (status, cleared) =
            send(&h.router, Method::POST, &url, Some(json!({"files":empty}))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cleared["files"], json!([]));
        assert!(h.objects.bytes.lock().is_empty());
    }
    assert_eq!(
        send(&h.router, Method::POST, &url, Some(binary_fixture()))
            .await
            .0,
        StatusCode::OK
    );
    h.objects.fail_delete.store(true, Ordering::SeqCst);
    assert_eq!(
        send(&h.router, Method::DELETE, &url, None).await.0,
        StatusCode::OK
    );
    assert!(h.store.get_template(&id).await.unwrap().is_none());
    assert_eq!(h.objects.bytes.lock().len(), 1, "删除失败只留下 orphan");
}

#[tokio::test]
async fn file_rejections_precede_every_write_and_never_echo_data() {
    let h = Harness::new(true).await;
    let mut cases = vec![
        (json!({}), "files"),
        (json!([false]), "files[0]"),
        (json!([{}]), "files[0].type"),
        (json!([{"type":"unknown-fixture"}]), "files[0].type"),
        (
            json!([{"type":"inline","path":null,"data":""}]),
            "files[0].path",
        ),
        (
            json!([{"type":"inline","path":"/workspace/a","data":8}]),
            "files[0].data",
        ),
        (
            json!([{"type":"inline","path":"/workspace/a","data":"","unknown-fixture":true}]),
            "files[0]",
        ),
    ];
    for data in [
        "YQ",
        "Y Q=",
        "YQ===",
        "YR==",
        "_w==",
        "AA=A",
        "not-base64-fixture",
    ] {
        cases.push((json!([inline("/workspace/a", data)]), "files[0].data"));
    }
    let long_part = format!("/workspace/{}", "a".repeat(256));
    let long_path = format!("/workspace/{}", vec!["b".repeat(255); 16].join("/"));
    let deep = format!("/workspace/{}", vec!["a"; 129].join("/"));
    for path in [
        "/workspace",
        "workspace/a",
        "/workspace/a//b",
        "/workspace/a/../b",
        "/workspace/a/./b",
        "/workspace/a\\b",
        "/workspace/a\0",
        "/workspace/é",
        "/workspace/a b",
        "/workspace/-a",
        "/workspace/a.",
        "/workspace/.git/hooks/a",
        "/workspace/a/.hidden",
        "/workspace/.codex/a",
        "/workspace/.managed-agents-test/a",
        "/workspace/oUTpuTs/a",
        "/workspace/a/CLAUDE.md",
        "/workspace/a/Agents.MD",
        &long_part,
        &long_path,
        &deep,
    ] {
        cases.push((json!([inline(path, "AA==")]), "files[0].path"));
    }
    for (a, b) in [("a", "a"), ("AZ", "az"), ("A", "a/b")] {
        cases.push((
            json!([
                inline(&format!("/workspace/{a}"), ""),
                inline(&format!("/workspace/{b}"), "")
            ]),
            "files",
        ));
    }
    for (files, field) in cases {
        let (status, error) = send(
            &h.router,
            Method::POST,
            TEMPLATE,
            Some(json!({"files":files})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}");
        assert_eq!(error["error"]["details"]["field"], field);
        let sanitized = error.to_string();
        assert!(
            !sanitized.contains("unknown-fixture")
                && !sanitized.contains("not-base64-fixture")
                && !sanitized.contains("/workspace/")
        );
    }
    let (status, error) = send(&h.router, Method::POST, TEMPLATE, Some(json!({"files":[inline("/workspace/a", ""), {"type":"file_id","path":"/workspace/b","file_id":"unused"}]}))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error["error"]["code"], "unsupported_contract");
    assert_eq!(error["error"]["details"]["reason"], "files_api_unavailable");
    for (files, details) in [
        (
            json!((0..51)
                .map(|i| inline(&format!("/workspace/f{i}"), ""))
                .collect::<Vec<_>>()),
            json!({"field":"files","reason":"too_many_files","maxFiles":50}),
        ),
        (
            json!([inline(
                "/workspace/f",
                &STANDARD.encode(vec![0; MAX_FILE_BYTES + 1])
            )]),
            json!({"field":"files[0].data","reason":"file_too_large","maxBytes":4194304}),
        ),
        (
            json!([
                inline("/workspace/a", &STANDARD.encode(vec![0; MAX_FILE_BYTES])),
                inline("/workspace/b", "AA==")
            ]),
            json!({"field":"files","reason":"batch_too_large","maxBytes":4194304}),
        ),
    ] {
        let (status, error) = send(
            &h.router,
            Method::POST,
            TEMPLATE,
            Some(json!({"files":files})),
        )
        .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(error["error"]["code"], "request_too_large");
        assert_eq!(error["error"]["details"], details);
    }
    assert_eq!(h.objects.puts.load(Ordering::SeqCst), 0);
    assert!(h
        .store
        .list_templates(&ResourceWindow::desc(20))
        .await
        .unwrap()
        .is_empty());
    assert!(h.bridge.calls.lock().is_empty());
}

#[tokio::test]
async fn application_seeds_once_attaches_and_survives_template_replacement_and_delete() {
    let h = Harness::new(true).await;
    let template = h.create(binary_fixture()).await;
    let (status, contents) = h.apply(&template).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(contents["status"], "pending");
    let id = contents["id"].as_str().unwrap();
    let app = h.store.get_application(id).await.unwrap().unwrap();
    assert_eq!(app.environment_template_id, template);
    assert_eq!(app.seed_sha256, BINARY_SEED);
    let binding = h.store.swarm_get_binding(id).await.unwrap().unwrap();
    assert!(binding.logical_id.is_empty());
    assert!(binding.last_run_id.is_none());
    assert_eq!(
        std::fs::read(PathBuf::from(&binding.workspace_path).join("b.bin")).unwrap(),
        [0, 1, 255]
    );
    assert_eq!(contents["files"][1]["size_bytes"], 3);
    assert!(uuid::Uuid::parse_str(contents["files"][1]["id"].as_str().unwrap()).is_ok());
    assert!(
        !contents.to_string().contains("AAH/")
            && !contents.to_string().contains(".bundle")
            && !contents.to_string().contains(&binding.workspace_path)
    );
    {
        let calls = h.bridge.calls.lock();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1["seedSha256"], BINARY_SEED);
        assert_eq!(calls[0].1["fileCount"], 2);
        assert_eq!(calls[0].1["totalBytes"], 8);
        assert_eq!(calls[0].1["files"][0]["path"], "/workspace/a.txt");
    }
    assert_eq!(
        send(
            &h.router,
            Method::POST,
            &template_url(&template),
            Some(json!({"files":[inline("/workspace/new", "AA==")]}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, new) = h.apply(&template).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(new["files"][0]["path"], "/workspace/new");
    assert_eq!(
        send(&h.router, Method::DELETE, &template_url(&template), None)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(h.apply(&template).await.0, StatusCode::NOT_FOUND);
    assert_eq!(h.store.get_application(id).await.unwrap(), Some(app));
    assert_eq!(
        send(&h.router, Method::GET, &format!("{ENVIRONMENT}/{id}"), None).await,
        (StatusCode::OK, contents.clone())
    );

    let (status, _) = send(&h.router, Method::POST, "/v1/agents/sessions", Some(json!({"logicalId":"seed-attach", "cwd":h._root.path(), "environment":{"type":"openai_hosted","environment_id":id}}))).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        h.store
            .swarm_get_binding(id)
            .await
            .unwrap()
            .unwrap()
            .logical_id,
        "seed-attach"
    );
    let url = h
        .client
        .config()
        .base_url
        .join(&format!("sandboxes/{id}/mcp"))
        .unwrap();
    let answer: Value = reqwest::Client::new()
        .post(url)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"Read"}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        STANDARD
            .decode(answer["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap(),
        [0, 1, 255]
    );
    assert_eq!(h.bridge.calls.lock()[2].1["mode"], "attach");
    assert_eq!(h.bridge.ordinary.load(Ordering::SeqCst), 0);
    h.service.shutdown_all().await;
}

#[tokio::test]
async fn corrupt_objects_and_unsupported_fields_never_seed_or_publish() {
    let h = Harness::new(true).await;
    let template = h.create(binary_fixture()).await;
    for fault in [
        ReadFault::Truncated,
        ReadFault::WrongDigest,
        ReadFault::TooLarge,
        ReadFault::Error(ObjectError::NotFound),
        ReadFault::Error(ObjectError::Permission),
        ReadFault::Error(ObjectError::Unavailable),
    ] {
        *h.objects.read_fault.lock() = Some(fault);
        let before = h.objects.reads.load(Ordering::SeqCst);
        let (status, body) = h.apply(&template).await;
        let expected_reads = if matches!(fault, ReadFault::Error(ObjectError::NotFound)) {
            2
        } else {
            1
        };
        assert_eq!(
            h.objects.reads.load(Ordering::SeqCst) - before,
            expected_reads
        );
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["error"]["code"], "template_storage_unavailable");
        assert!(!body.to_string().contains(".bundle"));
    }
    let mut definition = binary_fixture();
    definition["packages"] = json!({"python":["placeholder"]});
    let unsupported = h.create(definition).await;
    let before = h.objects.reads.load(Ordering::SeqCst);
    let (status, body) = h.apply(&unsupported).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body["error"]["details"]["param"],
        "environment_template.packages.python[0]"
    );
    assert_eq!(h.objects.reads.load(Ordering::SeqCst), before);
    assert!(h.bridge.calls.lock().is_empty());
    assert_eq!(h.count_bindings().await, 0);
}

#[tokio::test]
async fn in_flight_selection_reloads_a_retired_bundle_once_and_uses_only_the_new_row() {
    let h = Harness::new(true).await;
    let id = h.create(binary_fixture()).await;
    let old = h.store.get_template(&id).await.unwrap().unwrap().artifact;
    h.objects.hold_read.store(true, Ordering::SeqCst);
    let router = h.router.clone();
    let request = selection(&id);
    let mut apply =
        tokio::spawn(async move { send(&router, Method::POST, ENVIRONMENT, Some(request)).await });
    tokio::select! {
        _ = h.objects.entered.notified() => {}
        early = &mut apply => panic!("apply finished before the gated object read: {:?}", early.unwrap().0),
        _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {
            apply.abort();
            panic!("apply did not reach the gated object read");
        }
    }
    let new_file = inline("/workspace/new", "AA==");
    assert_eq!(
        send(
            &h.router,
            Method::POST,
            &template_url(&id),
            Some(json!({"files":[new_file]}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let current = h.store.get_template(&id).await.unwrap().unwrap().artifact;
    assert_ne!(old.seed_sha256, current.seed_sha256);
    assert!(!h.objects.bytes.lock().contains_key(&old.blob_key));
    h.objects.release.notify_one();

    let (status, info) = tokio::time::timeout(std::time::Duration::from_secs(5), &mut apply)
        .await
        .expect("apply did not finish after the gated read was released")
        .unwrap();
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(info["status"], "pending");
    assert_eq!(h.objects.reads.load(Ordering::SeqCst), 2);
    let logical_env_id = info["id"].as_str().unwrap();
    let snapshot = h
        .store
        .get_application(logical_env_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.files, current.manifest);
    assert_eq!(snapshot.seed_sha256, current.seed_sha256);
    let calls = h.bridge.calls.lock();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1["seedSha256"], current.seed_sha256);
    assert_eq!(
        calls[0].1["files"],
        json!([{"path": "/workspace/new", "data": "AA=="}])
    );
}

#[tokio::test]
async fn empty_templates_use_seed_without_objects_but_missing_storage_fails_nonempty_create() {
    let h = Harness::new(false).await;
    let (status, body) = send(&h.router, Method::POST, TEMPLATE, Some(binary_fixture())).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "template_storage_unavailable");
    let id = h
        .create(json!({"network":{"access":"enabled"},"files":null}))
        .await;
    let (status, environment) = h.apply(&id).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(environment["files"], json!([]));
    let calls = h.bridge.calls.lock();
    assert_eq!(calls[0].1["seedSha256"], EMPTY_SEED_SHA256);
    assert_eq!(calls[0].1["fileCount"], 0);
    assert_eq!(calls[0].1["totalBytes"], 0);
}

#[tokio::test]
async fn wire_rejects_old_bridge_and_every_mismatched_receipt_without_publishing() {
    let h = Harness::new(true).await;
    let id = h.create(binary_fixture()).await;
    for fault in [
        "404", "405", "version", "count", "bytes", "digest", "path", "identity",
    ] {
        *h.bridge.fault.lock() = Some(fault);
        let (status, response) = h.apply(&id).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{fault}");
        assert_eq!(response["error"]["code"], "sandbox_bridge_unavailable");
    }
    assert_eq!(h.count_bindings().await, 0);
    assert_eq!(h.bridge.ordinary.load(Ordering::SeqCst), 0);
    let ids: Vec<_> = h
        .bridge
        .calls
        .lock()
        .iter()
        .map(|(id, _, _)| id.clone())
        .collect();
    assert_eq!(ids.len(), 8);
    for id in ids {
        assert!(h.store.get_application(&id).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn maximum_file_contract_fits_seed_body_and_environment_delete_only_removes_the_snapshot() {
    let h = Harness::new(true).await;
    let data = STANDARD.encode(vec![0xff; MAX_FILE_BYTES]);
    let files = (0..50)
        .rev()
        .map(|i| {
            inline(
                &format!("/workspace/f{i:02}"),
                if i == 0 { &data } else { "" },
            )
        })
        .collect::<Vec<_>>();
    let template = h.create(json!({"files":files})).await;
    let (status, info) = h.apply(&template).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = info["id"].as_str().unwrap();
    {
        let calls = h.bridge.calls.lock();
        assert_eq!(calls[0].1["fileCount"], 50);
        assert_eq!(calls[0].1["totalBytes"], MAX_FILE_BYTES);
        assert!(calls[0].2 < 6 * 1024 * 1024);
    }
    assert_eq!(
        send(
            &h.router,
            Method::DELETE,
            &format!("{ENVIRONMENT}/{id}"),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert!(h.store.get_application(id).await.unwrap().is_none());
    assert!(h.store.swarm_get_binding(id).await.unwrap().is_none());
    assert_eq!(h.objects.bytes.lock().len(), 1);
}

#[tokio::test]
async fn template_overrides_and_automation_selection_remain_refused() {
    let h = Harness::new(true).await;
    let id = h.create(binary_fixture()).await;
    for (field, expected) in [
        ("environment_id", "environment.environment_id"),
        ("files", "environment.files"),
        ("env", "environment.env"),
        ("vault_ids", "environment.vault_ids"),
        ("network", "environment.network"),
    ] {
        let mut body = selection(&id);
        body["environment"][field] = json!(["fixture"]);
        let (status, body) = send(&h.router, Method::POST, ENVIRONMENT, Some(body)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["error"]["details"]["param"], expected);
    }
    let (status, body) = h.apply("not-a-template-id").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"]["details"]["field"],
        "environment.environment_template_id"
    );
    let (status, body) = send(&h.router, Method::POST, "/v1/agents/automations", Some(json!({
        "type":"periodic", "name":"fixture", "expression":"0 * * * *", "timezone":"UTC",
        "target":{"type":"new_session","environment":selection(&id)["environment"],"agent":{"model":"fixture"},"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"fixture"}]}]}
    }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body["error"]["details"]["param"],
        "target.environment.environment_template_id"
    );
    assert!(h.bridge.calls.lock().is_empty());
    assert_eq!(h.count_bindings().await, 0);
}
