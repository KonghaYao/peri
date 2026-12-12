use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt;
use std::sync::Mutex;

use axum::body::{to_bytes, Body};
use axum::extract::Request;
use axum::http::header::{HOST, LOCATION};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio::task::JoinHandle;

use super::*;

const ENV: &str = "env_vlt_wire_test";
const SESSION: &str = "wire-test-session";
const RUNTIME: &str = "/internal/v1/vault-runtime";

struct Exchange {
    method: Method,
    target: String,
    frame: bool,
    reply: Response,
}

impl Exchange {
    fn json(method: Method, target: impl Into<String>, body: Value) -> Self {
        Self {
            method,
            target: target.into(),
            frame: false,
            reply: Json(body).into_response(),
        }
    }

    fn control(verb: &str, body: Value) -> Self {
        Self::json(Method::POST, target(verb), body)
    }
}

struct Fixture {
    client: NativeVaultClient,
    path: PathBuf,
    remaining: Arc<Mutex<VecDeque<Exchange>>>,
    valid: Arc<AtomicBool>,
    server: JoinHandle<io::Result<()>>,
    _dir: TempDir,
}

impl Fixture {
    async fn new(exchanges: impl IntoIterator<Item = Exchange>) -> Self {
        // Darwin 的 Unix socket 路径很短，优先使用 /tmp。极简运行环境
        // 可能只有 TMPDIR；仍保留下方的路径长度和权限检查。
        let mut builder = tempfile::Builder::new();
        builder.prefix("pv-");
        let dir = match builder.tempdir_in("/tmp") {
            Err(error) if error.kind() == io::ErrorKind::NotFound => builder.tempdir(),
            result => result,
        }
        .unwrap();
        let parent = dir.path().canonicalize().unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = parent.join("v.sock");
        assert!(path.as_os_str().as_encoded_bytes().len() < 100);
        let listener = UnixListener::bind(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let authorization = Zeroizing::new(Uuid::new_v4().to_string());
        let client = NativeVaultClient::new(path.clone(), authorization.as_str()).unwrap();
        let expected = client.bearer.clone();
        let remaining = Arc::new(Mutex::new(exchanges.into_iter().collect::<VecDeque<_>>()));
        let valid = Arc::new(AtomicBool::new(true));
        let requests = Arc::clone(&remaining);
        let observations = Arc::clone(&valid);
        let router = Router::new().fallback(move |request: Request| {
            let next = requests.lock().unwrap().pop_front();
            let valid = Arc::clone(&observations);
            let expected = expected.clone();
            async move {
                let Some(next) = next else {
                    valid.store(false, Ordering::Relaxed);
                    return StatusCode::BAD_REQUEST.into_response();
                };
                let headers = request.headers();
                let correct = headers.get(AUTHORIZATION) == Some(&expected)
                    && headers.get(VERSION_HEADER).is_some_and(|v| v == "1")
                    && headers
                        .get(HOST)
                        .is_some_and(|v| v == "peri-vault-control.invalid")
                    && request.method() == next.method
                    && request
                        .uri()
                        .path_and_query()
                        .is_some_and(|v| v.as_str() == next.target);
                if !correct {
                    valid.store(false, Ordering::Relaxed);
                    return StatusCode::BAD_REQUEST.into_response();
                }
                if next.frame {
                    let content_type_ok = headers
                        .get(CONTENT_TYPE)
                        .is_some_and(|v| v == "application/octet-stream");
                    let body = to_bytes(request.into_body(), 6).await.unwrap_or_default();
                    if !content_type_ok || body.as_ref() != b"PVF1\0\0" {
                        valid.store(false, Ordering::Relaxed);
                        return StatusCode::BAD_REQUEST.into_response();
                    }
                }
                next.reply
            }
        });
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        Self {
            client,
            path,
            remaining,
            valid,
            server,
            _dir: dir,
        }
    }

    fn confirmed(&self) {
        assert!(
            self.valid.load(Ordering::Relaxed),
            "私有请求未遵守预期传输或顺序"
        );
        assert!(self.remaining.lock().unwrap().is_empty(), "未完成定向对账");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn target(verb: &str) -> String {
    format!("{CONTROL_PATH}/{ENV}/{verb}")
}

fn status(operation: Uuid, body: Value) -> Exchange {
    Exchange::json(
        Method::GET,
        format!("{}?operation={operation}", target("status")),
        body,
    )
}

fn reservation_operation(_session: &str) -> Uuid {
    Uuid::from_u128(1)
}
fn boot() -> String {
    format!("boot_{}", "a".repeat(32))
}
fn sandbox() -> String {
    format!("sbx_{}", "b".repeat(32))
}
fn run_id() -> String {
    format!("run_{}", "c".repeat(24))
}
fn empty_plan() -> NetworkPlan {
    NetworkPlan {
        endpoints: vec![],
        inject_hosts: vec![],
    }
}
fn plan_body() -> Value {
    json!({ "hosts": [], "allowedDomains": [], "credentials": [] })
}

fn handshake() -> Exchange {
    Exchange::json(
        Method::GET,
        RUNTIME,
        json!({
            "vault_runtime": 1, "bootId": boot(), "fenceEpoch": 0,
            "available": true, "provider": "linux-process-group", "providerSupported": true, "bootConfirmed": true,
            "srt": { "available": true, "version": SRT_VERSION, "fingerprint": SRT_FINGERPRINT },
        }),
    )
}

fn env(root: Uuid) -> Value {
    json!({
        "vault_runtime": 1, "bootId": boot(), "fenceEpoch": 0,
        "operationId": reservation_operation(SESSION), "logicalEnvId": ENV, "sandboxId": sandbox(),
        "sessionId": SESSION, "rootId": root, "workspacePath": format!("/sandbox/{}/workspace", sandbox()),
        "generation": 1, "reservationState": "live", "state": "reserved", "runId": null,
    })
}

fn owner() -> (Uuid, Mount, MountIdentity) {
    let root = Uuid::new_v4();
    let identity = serde_json::from_value::<Environment>(env(root))
        .unwrap()
        .identity(reservation_operation(SESSION))
        .unwrap();
    let mount = Mount {
        logical_id: SESSION.to_owned(),
        generation: 1,
        vault_ids: vec![],
        allowed_domains: None,
    };
    (root, mount, identity)
}

#[tokio::test]
async fn validates_through_the_fixed_unix_authority_and_refuses_an_untrusted_inode() {
    let validated = Exchange::json(
        Method::POST,
        format!("{CONTROL_PATH}/env_vlt_preflight/validate"),
        json!({
            "vault_runtime": 1, "plan": plan_body(),
        }),
    );
    let fixture = Fixture::new([handshake(), validated]).await;
    let plan = fixture.client.validate(None, &[]).await.unwrap();
    assert!(plan.endpoints.is_empty() && plan.inject_hosts.is_empty());
    std::fs::set_permissions(&fixture.path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        fixture.client.probe().await,
        Err(VaultBridgeError::Unavailable)
    ));
    fixture.confirmed();
}

#[tokio::test]
async fn private_probe_requires_a_supported_provider_and_previous_boot_confirmation() {
    let unavailable = |provider_supported: bool, boot_confirmed: bool| {
        Exchange::json(
            Method::GET,
            RUNTIME,
            json!({
                "vault_runtime": 1, "bootId": boot(), "fenceEpoch": 0,
                "available": true, "provider": "linux-process-group", "providerSupported": provider_supported,
                "bootConfirmed": boot_confirmed,
                "srt": { "available": true, "version": SRT_VERSION, "fingerprint": SRT_FINGERPRINT },
            }),
        )
    };
    let fixture = Fixture::new([
        unavailable(true, false),
        unavailable(false, true),
        handshake(),
    ])
    .await;
    let writer = fixture.client.clone().writer().unwrap();
    assert!(matches!(
        writer.probe().await,
        Err(VaultBridgeError::Unavailable)
    ));
    assert!(matches!(
        writer.probe().await,
        Err(VaultBridgeError::Unavailable)
    ));
    assert!(writer.probe().await.is_ok());
    assert!(crate::actor::vault_drain::VaultDrain::acquire(&fixture.path).is_err());
    drop(writer);
    assert!(crate::actor::vault_drain::VaultDrain::acquire(&fixture.path).is_ok());
    fixture.confirmed();
}

#[tokio::test]
async fn a_redirect_is_not_followed_even_to_the_same_unix_listener() {
    let redirect = (
        StatusCode::TEMPORARY_REDIRECT,
        [(LOCATION, "/not-a-vault-route")],
        Body::empty(),
    )
        .into_response();
    let exchange = Exchange {
        reply: redirect,
        ..handshake()
    };
    let fixture = Fixture::new([exchange]).await;
    assert!(matches!(
        fixture.client.probe().await,
        Err(VaultBridgeError::Unavailable)
    ));
    fixture.confirmed();
}

#[tokio::test]
async fn reserve_rechecks_a_parseable_reply_at_the_original_environment_and_operation() {
    let (root, _, _) = owner();
    let operation = reservation_operation(SESSION);
    let mut wrong = env(root);
    wrong["rootId"] = json!(Uuid::new_v4());
    let fixture = Fixture::new([
        handshake(),
        Exchange::control("reserve", wrong),
        status(operation, env(root)),
    ])
    .await;
    let reserved = fixture
        .client
        .reserve(operation, SESSION, ENV, &root.to_string())
        .await
        .unwrap();
    assert_eq!(reserved.sandbox_id, sandbox());
    fixture.confirmed();
}

#[tokio::test]
async fn reconcile_cannot_adopt_another_generation_and_prepare_replay_cannot_sign() {
    let (root, mount, identity) = owner();
    let operation = Uuid::new_v4();
    let mut wrong = env(root);
    wrong["generation"] = json!(2);
    let fixture = Fixture::new([
        Exchange::json(Method::GET, target("status"), env(root)),
        handshake(),
        Exchange::control("reconcile", wrong.clone()),
        status(reservation_operation(SESSION), wrong),
    ])
    .await;
    assert!(matches!(
        fixture
            .client
            .prepare(&mount, &identity, operation, &empty_plan(), &[])
            .await,
        Err(VaultBridgeError::OutcomeUnknown)
    ));
    fixture.confirmed();

    let replay = json!({"vault_runtime": 1, "bootId": boot(), "fenceEpoch": 0, "operationId": operation,
        "logicalEnvId": ENV, "sandboxId": sandbox(), "generation": 1, "state": "prepared", "runId": null, "replayed": true});
    let fixture = Fixture::new([
        Exchange::json(Method::GET, target("status"), env(root)),
        handshake(),
        Exchange::control("reconcile", env(root)),
        Exchange::control("prepare", replay.clone()),
        status(operation, replay),
    ])
    .await;
    assert!(matches!(
        fixture
            .client
            .prepare(&mount, &identity, operation, &empty_plan(), &[])
            .await,
        Err(VaultBridgeError::OutcomeUnknown)
    ));
    fixture.confirmed();
}

#[tokio::test]
async fn an_unknown_start_and_cloned_permit_only_read_back_the_same_live_run() {
    let (root, mount, identity) = owner();
    let operation = Uuid::new_v4();
    let mut header = HeaderValue::from_str(&format!("permit_{}", Uuid::new_v4().simple())).unwrap();
    header.set_sensitive(true);
    let permit = VaultPermit {
        mount,
        identity,
        operation_id: operation,
        boot_id: boot(),
        fence_epoch: 0,
        wire_permit: Some(Arc::new(WirePermit {
            header,
            submitted: AtomicBool::new(false),
            expires_at: SystemTime::now() + Duration::from_secs(20),
        })),
    };
    let result = json!({"vault_runtime": 1, "bootId": boot(), "fenceEpoch": 0, "operationId": operation,
        "logicalEnvId": ENV, "sandboxId": sandbox(), "generation": 1, "state": "ready", "runId": run_id()});
    let mut live = env(root);
    live["state"] = json!("ready");
    live["runId"] = json!(run_id());
    live["operation"] = json!({ "operationId": operation, "state": "ready" });
    let fixture = Fixture::new([
        handshake(),
        Exchange {
            frame: true,
            reply: StatusCode::SERVICE_UNAVAILABLE.into_response(),
            ..Exchange::control("start", Value::Null)
        },
        status(operation, result.clone()),
        Exchange::json(Method::GET, target("status"), live.clone()),
        status(operation, result),
        Exchange::json(Method::GET, target("status"), live),
    ])
    .await;
    let plan = empty_plan();
    let started = fixture
        .client
        .start(&permit, VaultStart::empty(&plan))
        .await
        .unwrap();
    let replayed = fixture
        .client
        .start(&permit.clone(), VaultStart::empty(&plan))
        .await
        .unwrap();
    assert_eq!(started.run_id, run_id());
    assert_eq!(replayed.run_id, started.run_id);
    fixture.confirmed();
}

#[tokio::test]
async fn fence_requires_the_target_stop_record_not_just_a_later_global_epoch() {
    let (root, mount, identity) = owner();
    let operation = reservation_operation(SESSION);
    let mut closed = env(root);
    closed["fenceEpoch"] = json!(1);
    closed["state"] = json!("closed");
    let fixture = Fixture::new([
        Exchange::json(Method::GET, target("status"), env(root)),
        Exchange::control("fence", json!({})),
        status(operation, closed.clone()),
    ])
    .await;
    assert!(fixture.client.fence(&mount, &identity).await.is_err());
    fixture.confirmed();

    closed["lastFencedEpoch"] = json!(1);
    let fixture = Fixture::new([
        Exchange::json(Method::GET, target("status"), env(root)),
        Exchange::control("fence", Value::Null),
        status(operation, closed.clone()),
    ])
    .await;
    assert_eq!(
        fixture.client.fence(&mount, &identity).await,
        Err(VaultBridgeError::StopUnconfirmed)
    );
    fixture.confirmed();

    closed["quiescent"] = json!(true);
    let fixture = Fixture::new([
        Exchange::json(Method::GET, target("status"), env(root)),
        Exchange {
            reply: StatusCode::SERVICE_UNAVAILABLE.into_response(),
            ..Exchange::control("fence", Value::Null)
        },
        status(operation, closed),
    ])
    .await;
    fixture.client.fence(&mount, &identity).await.unwrap();
    fixture.confirmed();
}
