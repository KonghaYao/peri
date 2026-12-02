use std::io::Write;
use std::os::fd::IntoRawFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::auth::ExpectedToken;
use crate::lifecycle::worker::{Worker, WorkerFuture, WorkerSpec, WorkerStopError};
use crate::settings::Profile;

use super::launch::Executor;
use super::policy::{Deployment, Plan};
use super::registry::Journal;
use super::runtime::Runtime;
use super::{frame, routes, Error};

const ENV: &str = "env_vlt_fixture";
const CONTROL: &str = "/internal/v1/vault-sandboxes";
const KEY: &str = "vault-test-only";

#[derive(Debug)]
struct WorkerStub;

impl Worker for WorkerStub {
    fn stop(&self) -> WorkerFuture<'_, Result<(), WorkerStopError>> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct Stub {
    starts: AtomicUsize,
    stop_unconfirmed: AtomicBool,
}

impl Executor for Stub {
    fn verify(&self) -> Result<(), Error> {
        Ok(())
    }
    fn confirm_all_stopped(&self) -> Result<(), Error> {
        self.confirm_stopped("")
    }
    fn confirm_stopped(&self, _: &str) -> Result<(), Error> {
        (!self.stop_unconfirmed.load(Ordering::SeqCst))
            .then_some(())
            .ok_or_else(Error::unconfirmed)
    }
    fn start(
        &self,
        _: WorkerSpec,
        _: Plan,
        frame: Option<Zeroizing<Vec<u8>>>,
    ) -> WorkerFuture<'_, Result<Arc<dyn Worker>, Error>> {
        Box::pin(async move {
            assert!(frame
                .as_ref()
                .is_some_and(|frame| frame[4..].starts_with(b"SRTS1\n")));
            self.starts.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(WorkerStub) as Arc<dyn Worker>)
        })
    }
    fn stop<'a>(
        &'a self,
        id: &'a str,
        _: Option<Arc<dyn Worker>>,
    ) -> WorkerFuture<'a, Result<(), Error>> {
        Box::pin(async move { self.confirm_stopped(id) })
    }
}

fn deployment() -> Deployment {
    Deployment::from_profile(Some(&Profile {
        allowed_domains: vec!["api.example.com:443".into()],
        vault_credential_hosts: vec!["api.example.com".into()],
        runtime_read_paths: vec![],
        memory_max: "1G".into(),
        tasks_max: 128,
        cpu_quota: "100%".into(),
    }))
}

fn plan_request() -> Value {
    json!({"credentials":[{"name":"FIXTURE_KEY","networking":"limited","allowedHosts":["api.example.com"]}]})
}

fn pv_frame() -> Vec<u8> {
    [
        b"PVF1\0\x01\0\x0bFIXTURE_KEY\0\0\0\x0b".as_slice(),
        b"fixture-key",
    ]
    .concat()
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let result = app.clone().oneshot(request).await.unwrap();
    let status = result.status();
    let body = to_bytes(result.into_body(), 65536).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn call(app: &Router, method: &'static str, path: &str, value: Value) -> (StatusCode, Value) {
    send(
        app,
        Request::builder()
            .method(method)
            .uri(path)
            .header("Authorization", format!("Bearer {KEY}"))
            .header("x-peri-vault-runtime", "1")
            .header("Content-Type", "application/json")
            .body(Body::from(value.to_string()))
            .unwrap(),
    )
    .await
}

async fn control(app: &Router, op: &str, payload: Value) -> Value {
    let (status, body) = call(app, "POST", &format!("{CONTROL}/{ENV}/{op}"), payload).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn private_wire_one_use_permit_and_confirmed_retirement() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let executor = Arc::new(Stub::default());
    let runtime = Runtime::new(
        Journal::lock(root.path().to_owned()).unwrap(),
        executor.clone(),
        deployment(),
        vec![],
        0,
    )
    .unwrap();
    let app = routes::app(runtime.clone(), ExpectedToken::new(KEY).unwrap());
    let unauthorized = Request::builder()
        .uri("/internal/v1/vault-runtime")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, unauthorized).await.0, StatusCode::UNAUTHORIZED);
    let (status, handshake) = call(&app, "GET", "/internal/v1/vault-runtime", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        handshake["srt"]["fingerprint"],
        peri_sandbox_protocol::SRT_FINGERPRINT
    );

    let reservation_id = Uuid::new_v4();
    let root_id = Uuid::new_v4();
    let row = control(
        &app,
        "reserve",
        json!({"bootId":handshake["bootId"],"generation":1,
        "operationId":reservation_id,"sessionId":"session","rootId":root_id}),
    )
    .await;
    let plan = control(&app, "validate", plan_request()).await["plan"].clone();
    let owner = json!({"bootId":handshake["bootId"],"fenceEpoch":0,"generation":1,
        "operationId":reservation_id,"rootId":root_id,"sessionId":"session",
        "sandboxId":row["sandboxId"],"workspacePath":row["workspacePath"]});
    let mut binding = owner.clone();
    binding["plan"] = plan;
    control(&app, "reconcile", binding.clone()).await;
    let operation = Uuid::new_v4();
    binding["operationId"] = json!(operation);
    let permit = control(&app, "prepare", binding.clone()).await;
    assert!(control(&app, "prepare", binding)
        .await
        .get("permitId")
        .is_none());

    let start = || {
        Request::builder()
            .method("POST")
            .uri(format!("{CONTROL}/{ENV}/start"))
            .header("Authorization", format!("Bearer {KEY}"))
            .header("x-peri-vault-runtime", "1")
            .header("content-type", "application/octet-stream")
            .header("x-peri-vault-permit", permit["permitId"].as_str().unwrap())
            .header("x-peri-vault-operation", operation.to_string())
            .header("x-peri-vault-generation", "1")
            .body(Body::from(pv_frame()))
            .unwrap()
    };
    let (status, ready) = send(&app, start()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ready["state"], "ready");
    assert_eq!(send(&app, start()).await.1, ready);
    assert_eq!(executor.starts.load(Ordering::SeqCst), 1);

    executor.stop_unconfirmed.store(true, Ordering::SeqCst);
    let path = format!("{CONTROL}/{ENV}/fence");
    assert_eq!(
        call(&app, "POST", &path, owner.clone()).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let (_, stopped) = call(&app, "GET", &format!("{CONTROL}/{ENV}/status"), Value::Null).await;
    assert_eq!(stopped["state"], "stop_failed");
    assert_eq!(stopped["quiescent"], false);
    assert_eq!(stopped["fenceEpoch"], 1);

    executor.stop_unconfirmed.store(false, Ordering::SeqCst);
    let mut current = owner;
    current["fenceEpoch"] = json!(1);
    control(&app, "fence", current.clone()).await;
    current["fenceEpoch"] = json!(2);
    control(&app, "close", current).await;
    let (_, closed) = call(&app, "GET", &format!("{CONTROL}/{ENV}/status"), Value::Null).await;
    assert_eq!(closed["reservationState"], "closed");
    assert_eq!(closed["quiescent"], true);
    let journal = std::fs::read_to_string(root.path().join("vault-reservations.json")).unwrap();
    assert!(
        !journal.contains("fixture-key")
            && !journal.contains("permit_")
            && !journal.contains(&operation.to_string())
    );
}

#[test]
fn generated_policy_and_frame_drive_the_embedded_srt_source() {
    let plan = deployment()
        .compile(serde_json::from_value(plan_request()).unwrap())
        .unwrap();
    let mut malformed = pv_frame();
    malformed.push(0);
    assert!(frame::translate(&malformed, &plan).is_err());
    let sealed = frame::translate(&pv_frame(), &plan).unwrap().unwrap();
    let (read, mut write) = std::io::pipe().unwrap();
    let fd = read.into_raw_fd();
    let mut policy = json!({"network":{"allowedDomains":[],"deniedDomains":[]},"filesystem":{"denyRead":[],"allowWrite":[],"denyWrite":[]}});
    plan.apply(
        &mut policy,
        Some(fd),
        std::path::Path::new("/run/owned-vault-ca"),
    );
    assert!(!policy.to_string().contains("fixture-key"));
    write.write_all(&sealed).unwrap();
    drop(write);
    let source = srt_proxy::source::read_fd(fd, &policy, Duration::from_millis(500))
        .expect("real SRT should accept its generated policy and secret frame");
    let fake = source.mask_env()["FIXTURE_KEY"].clone();
    assert_ne!(fake, "fixture-key");
    let mut headers = vec![
        (
            "authorization".into(),
            format!("Bearer {fake}").into_bytes(),
        ),
        ("x-api-key".into(), fake.as_bytes().to_vec()),
        ("x-other".into(), fake.as_bytes().to_vec()),
    ];
    assert!(source
        .inject("other.example.com", &mut headers)
        .unwrap()
        .is_empty());
    assert_eq!(
        source.inject("api.example.com", &mut headers).unwrap(),
        vec![0, 1]
    );
    assert_eq!(&headers[0].1, b"Bearer fixture-key");
    assert_eq!(&headers[1].1, b"fixture-key");
    assert_eq!(headers[2].1, fake.as_bytes());
    assert_eq!(source.guard("api.example.com").unwrap()[0], b"fixture-key");
}
