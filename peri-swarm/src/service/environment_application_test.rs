use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::Url;

use super::*;
use crate::domain::template_bundle::{InlineSeedFile, EMPTY_SEED_SHA256};
use crate::domain::{ItemOrder, TemplateArtifact, TemplateDefinition};
use crate::objects::TemplateObjectError;
use crate::sandbox::SandboxClientConfig;
use crate::store::{EnvironmentApplicationStore, MemorySwarmStore, TemplateStore};

#[derive(Clone, Default)]
struct Calls(Arc<Mutex<Vec<Value>>>);

async fn receipt(
    State(calls): State<Calls>,
    Path(id): Path<String>,
    Json(request): Json<Value>,
) -> Response {
    calls.0.lock().unwrap().push(request.clone());
    if request["mode"] == "abort" {
        return StatusCode::NO_CONTENT.into_response();
    }
    let hash = Sha256::digest(format!("peri-sandbox-session:{id}"));
    let hex: String = hash[..16].iter().map(|b| format!("{b:02x}")).collect();
    let sandbox = format!("sbx_{hex}");
    // Host-native absolute path; the same id must always yield the same string
    // because attach compares the receipt with the stored binding verbatim.
    let workspace = std::env::temp_dir()
        .join("peri-seed-fixture")
        .join(&sandbox)
        .join("workspace");
    Json(json!({
        "version": 1, "sandboxId": sandbox, "logicalEnvId": id,
        "workspacePath": workspace,
        "seedSha256": request["seedSha256"], "fileCount": 0, "totalBytes": 0,
    }))
    .into_response()
}

#[tokio::test]
async fn only_a_proven_rollback_sends_abort_and_lost_commit_ack_is_reconciled() {
    let calls = Calls::default();
    let router = Router::new()
        .route("/v1/sandboxes/{id}/seed", post(receipt))
        .with_state(calls.clone());
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    let bridge = BunSandboxClient::new(SandboxClientConfig {
        base_url: Url::parse(&format!("http://{addr}")).unwrap(),
        token: Some("fixture-only".into()),
    });
    let store = MemorySwarmStore::new();
    let template = "tmpl_fixture";
    store
        .create_template(TemplateRow::new(
            template.into(),
            1,
            1,
            TemplateDefinition::default(),
        ))
        .await
        .unwrap();

    store.fail_next_binding_write();
    let resolved = resolve_template_application(&store, None, template)
        .await
        .unwrap();
    let id = resolved.snapshot.logical_env_id.clone();
    assert!(publish(&store, &bridge, template, resolved).await.is_err());
    assert!(store.get_application(&id).await.unwrap().is_none());
    assert!(store
        .swarm_list_bindings(None, ItemOrder::Asc, 1)
        .await
        .unwrap()
        .is_empty());
    let requests = calls.0.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["mode"], "create");
    assert_eq!(requests[1]["mode"], "abort");
    assert_eq!(requests[1]["seedSha256"], EMPTY_SEED_SHA256);
    assert!(requests[1].get("files").is_none());

    store.fail_next_binding_write_after_commit();
    let resolved = resolve_template_application(&store, None, template)
        .await
        .unwrap();
    let expected = resolved.snapshot.clone();
    assert_eq!(
        publish(&store, &bridge, template, resolved)
            .await
            .unwrap()
            .status,
        EnvironmentStatus::Pending
    );
    assert_eq!(
        store
            .get_application(&expected.logical_env_id)
            .await
            .unwrap(),
        Some(expected)
    );
    let requests = calls.0.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[2]["mode"], "create");
    assert_eq!(requests[3]["mode"], "attach"); // 不重播 create，不 abort 已提交的资源。
    task.abort();
}

struct Object(Vec<u8>);

#[async_trait::async_trait]
impl TemplateObjectStore for Object {
    async fn get_bounded(&self, _: &str) -> Result<Vec<u8>, TemplateObjectError> {
        Ok(self.0.clone())
    }
    async fn put_if_absent(&self, _: &str, _: &[u8]) -> Result<(), TemplateObjectError> {
        unreachable!()
    }
    async fn delete(&self, _: &str) -> Result<(), TemplateObjectError> {
        unreachable!()
    }
}

#[tokio::test]
async fn valid_object_hash_cannot_substitute_for_manifest_or_seed_digest() {
    let file = InlineSeedFile::new("/workspace/a.bin".into(), vec![0, 0xff]).unwrap();
    let bundle = TemplateBundle::new(vec![file]).unwrap();
    let object = Object(bundle.encode());
    let digest = bundle_sha256(&object.0);
    for corrupt_manifest in [false, true] {
        let store = MemorySwarmStore::new();
        let id = "tmpl_fixture";
        let mut row = TemplateRow::new(id.into(), 1, 1, TemplateDefinition::default());
        row.artifact = TemplateArtifact {
            manifest: bundle.manifest(),
            bundle_sha256: digest.clone(),
            blob_key: format!("{}/{id}/{digest}.bundle", object.key_prefix()),
            bundle_bytes: object.0.len() as u64,
            seed_sha256: bundle.seed_sha256(),
        };
        if corrupt_manifest {
            row.artifact.manifest[0].sha256 = "f".repeat(64);
        } else {
            row.artifact.seed_sha256 = "f".repeat(64);
        }
        store.create_template(row).await.unwrap();
        let error = resolve_template_application(&store, Some(&object), id)
            .await
            .err()
            .unwrap();
        assert_eq!(error.code(), ErrorCode::TemplateStorageUnavailable);
    }
}
