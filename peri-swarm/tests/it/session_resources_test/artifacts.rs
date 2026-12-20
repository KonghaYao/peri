//! Session artifact REST surface: the four official routes backed by the real
//! in-memory store and a temporary filesystem blob backend.
//!
//! Upload (`POST`) is not part of the official YAML and its placeholder route
//! is removed; these tests cover the live contract (list/get/delete/content,
//! Range, ETag, `If-None-Match`), the fail-closed `503` when no artifact
//! service is attached, and that no storage location or credential leaks.

use std::time::Duration;

use axum::http::HeaderMap;
use axum::response::IntoResponse;
use peri_swarm::artifacts::blob::cas_key;
use peri_swarm::artifacts::{ArtifactBlobStore, ArtifactOptions, ArtifactService, OpenDalBlobs};
use peri_swarm::config::{ArtifactsBackend, ArtifactsConfig, FsArtifactsConfig};
use peri_swarm::domain::{
    ArtifactRow, EnvironmentKind, EnvironmentRef, SessionAgentAttributes, SessionState, SwarmError,
};
use peri_swarm::store::SwarmSessionRow;
use sha2::{Digest, Sha256};

use super::*;

struct ArtifactHarness {
    router: Router,
    store: Arc<MemorySwarmStore>,
    blobs_root: TempDir,
    staging: TempDir,
    _workspace: TempDir,
}

fn artifact_harness() -> ArtifactHarness {
    let workspace = tempfile::tempdir().expect("workspace");
    let blobs_root = tempfile::tempdir().expect("blob root");
    let staging = tempfile::tempdir().expect("staging");
    let env = HashMap::from([
        (API_KEY_ENV.to_owned(), TOKEN.to_owned()),
        (
            WORKSPACE_ROOT_ENV.to_owned(),
            workspace.path().to_string_lossy().into_owned(),
        ),
    ]);
    let config = SwarmConfig::from_env_map(|name| env.get(name).cloned()).expect("config");
    let store = Arc::new(MemorySwarmStore::new());
    let service = Arc::new(InMemorySwarmService::new(
        Arc::clone(&store) as Arc<dyn SwarmStore>,
        ServiceConfig::default(),
    ));
    let artifacts_config = ArtifactsConfig {
        backend: ArtifactsBackend::Fs(FsArtifactsConfig {
            root: blobs_root.path().to_path_buf(),
        }),
        staging_dir: staging.path().to_path_buf(),
        max_file_bytes: 1024 * 1024,
        read_concurrency: 4,
        io_timeout: Duration::from_secs(5),
    };
    let blobs = Arc::new(OpenDalBlobs::from_config(&artifacts_config).expect("blob backend"));
    let artifact_service = Arc::new(ArtifactService::new(
        Arc::clone(&store) as Arc<dyn SwarmStore>,
        blobs as Arc<dyn ArtifactBlobStore>,
        ArtifactOptions::from_config(&artifacts_config),
    ));
    let state = AppState::new(service, Arc::new(config)).with_artifacts(artifact_service);
    ArtifactHarness {
        router: build_router(state),
        store,
        blobs_root,
        staging,
        _workspace: workspace,
    }
}

fn hosted(environment_id: &str) -> EnvironmentRef {
    EnvironmentRef {
        kind: EnvironmentKind::OpenAiHosted,
        id: Some(environment_id.to_owned()),
    }
}

fn sha_hex(content: &[u8]) -> String {
    let digest = Sha256::digest(content);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn session_row(logical_id: &str, environment: EnvironmentRef) -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: logical_id.to_owned(),
        root_session_id: format!("root-{logical_id}"),
        actor_key: format!("agent/{logical_id}"),
        cwd: "/workspace".to_owned(),
        state: SessionState::Idle,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: SessionAgentAttributes::default(),
        environment,
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq: 0,
    }
}

async fn seed_session(h: &ArtifactHarness, logical_id: &str, environment: EnvironmentRef) {
    h.store
        .swarm_upsert_session(session_row(logical_id, environment))
        .await
        .expect("seed session");
}

async fn seed_row(
    h: &ArtifactHarness,
    logical_id: &str,
    artifact_id: &str,
    name: &str,
    sha256: &str,
    created_at: i64,
) {
    h.store
        .swarm_artifacts()
        .expect("artifacts port")
        .create_artifact(
            &format!("root-{logical_id}"),
            ArtifactRow {
                artifact_id: artifact_id.to_owned(),
                logical_id: logical_id.to_owned(),
                name: name.to_owned(),
                sha256: sha256.to_owned(),
                metadata: serde_json::Map::new(),
                source: "upload".to_owned(),
                created_at,
                expires_at: None,
                idempotency_key: None,
            },
        )
        .await
        .expect("seed artifact row");
}

/// Seed the metadata row and the matching content-addressed blob file.
async fn seed_artifact(
    h: &ArtifactHarness,
    logical_id: &str,
    artifact_id: &str,
    name: &str,
    content: &[u8],
    created_at: i64,
) -> String {
    let sha = sha_hex(content);
    let key = cas_key(&sha).expect("cas key");
    let path = h.blobs_root.path().join(&key);
    std::fs::create_dir_all(path.parent().expect("cas parent")).expect("blob dirs");
    std::fs::write(&path, content).expect("blob write");
    seed_row(h, logical_id, artifact_id, name, &sha, created_at).await;
    sha
}

struct Raw {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

async fn raw(router: &Router, method: Method, uri: &str, headers: &[(&str, &str)]) -> Raw {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {TOKEN}"));
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = router
        .clone()
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec();
    Raw {
        status,
        headers,
        body,
    }
}

fn header<'a>(response: &'a Raw, name: &str) -> &'a str {
    response
        .headers
        .get(name)
        .unwrap_or_else(|| panic!("missing header {name}"))
        .to_str()
        .expect("header text")
}

fn raw_json(response: &Raw) -> Value {
    serde_json::from_slice(&response.body).unwrap_or_else(|error| {
        panic!(
            "expected JSON body, got {}: {error}",
            String::from_utf8_lossy(&response.body)
        )
    })
}

fn assert_no_leak(response: &Raw, h: &ArtifactHarness) {
    let body = String::from_utf8_lossy(&response.body);
    for root in [h.blobs_root.path(), h.staging.path()] {
        let root = root.to_string_lossy();
        assert!(!body.contains(root.as_ref()), "body leaked {root}: {body}");
        for (_, value) in response.headers.iter() {
            assert!(
                !value.to_str().unwrap_or_default().contains(root.as_ref()),
                "header leaked {root}"
            );
        }
    }
    assert!(!body.contains(TOKEN), "body leaked the bearer token");
}

#[tokio::test]
async fn all_artifact_routes_require_a_bearer_token() {
    let h = artifact_harness();
    let cases = [
        (Method::GET, "/v1/agents/sessions/agent-x/artifacts"),
        (Method::GET, "/v1/agents/sessions/agent-x/artifacts/art_1"),
        (
            Method::DELETE,
            "/v1/agents/sessions/agent-x/artifacts/art_1",
        ),
        (
            Method::GET,
            "/v1/agents/sessions/agent-x/artifacts/art_1/content",
        ),
    ];
    for (method, uri) in cases {
        let (status, error) = send(&h.router, method.clone(), uri, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}: {error}");
        assert_eq!(error["error"]["type"], json!("authentication_error"));
        assert_eq!(error["error"]["code"], json!("unauthorized"));
    }
}

#[tokio::test]
async fn unconfigured_artifact_service_fails_closed_with_storage_unavailable() {
    let h = harness();
    let cases = [
        (Method::GET, "/v1/agents/sessions/agent-x/artifacts"),
        (Method::GET, "/v1/agents/sessions/agent-x/artifacts/art_1"),
        (
            Method::DELETE,
            "/v1/agents/sessions/agent-x/artifacts/art_1",
        ),
        (
            Method::GET,
            "/v1/agents/sessions/agent-x/artifacts/art_1/content",
        ),
    ];
    for (method, uri) in cases {
        let (status, error) = send(&h.router, method.clone(), uri, None, Some(TOKEN)).await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{method} {uri}: {error}"
        );
        assert_eq!(error["error"]["type"], json!("api_error"));
        assert_eq!(error["error"]["code"], json!("storage_unavailable"));
        assert_eq!(
            error["error"]["message"],
            json!("artifact storage is unavailable")
        );
        assert_eq!(error["error"]["param"], json!(null));
        assert_eq!(error["error"]["details"], json!(null));
        let rendered = error.to_string();
        for leaked in ["/tmp", "bucket", "secret", "staging"] {
            assert!(!rendered.contains(leaked), "leaked {leaked}: {rendered}");
        }
    }
}

#[tokio::test]
async fn invalid_queries_fail_with_400_and_post_is_removed() {
    let h = artifact_harness();
    seed_session(&h, "agent-a", EnvironmentRef::none()).await;
    let base = "/v1/agents/sessions/agent-a/artifacts";

    let cases: [(&str, Option<&str>); 9] = [
        ("limit=0", Some("limit")),
        ("limit=101", Some("limit")),
        ("limit=abc", Some("limit")),
        ("order=sideways", None),
        ("unknown=1", Some("unknown")),
        ("limit=1&limit=2", Some("limit")),
        ("after=bad%0A", Some("after")),
        ("environment_id=bad%0A", Some("environment_id")),
        ("after=a%00b", Some("after")),
    ];
    for (query, field) in cases {
        let (status, error) = send(
            &h.router,
            Method::GET,
            &format!("{base}?{query}"),
            None,
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {error}");
        assert_eq!(error["error"]["type"], json!("invalid_request_error"));
        assert_eq!(error["error"]["code"], json!("invalid_query"), "{query}");
        match field {
            Some(field) => {
                assert_eq!(error["error"]["param"], json!(field), "{query}");
                assert_eq!(error["error"]["details"]["field"], json!(field), "{query}");
            }
            None => {
                assert_eq!(error["error"]["param"], json!(null), "{query}");
                assert_eq!(
                    error["error"]["details"]["received"],
                    json!("sideways"),
                    "{query}"
                );
            }
        }
    }

    // The placeholder POST route is gone: the method mismatch stays a JSON
    // envelope and creates nothing.
    let (status, error) = send(
        &h.router,
        Method::POST,
        base,
        Some(json!({ "name": "forbidden.txt" })),
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{error}");
    assert_eq!(error["error"]["type"], json!("invalid_request_error"));
    assert_eq!(error["error"]["code"], json!("method_not_allowed"));
    let (status, page) = send(&h.router, Method::GET, base, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["data"], json!([]));
    assert_eq!(page["first_id"], json!(null));
    assert_eq!(page["last_id"], json!(null));
    assert_eq!(page["has_more"], json!(false));
}

#[tokio::test]
async fn list_paginates_orders_filters_and_reports_empty_pages() {
    let h = artifact_harness();
    seed_session(&h, "agent-a", hosted("env-1")).await;
    seed_session(&h, "agent-empty", EnvironmentRef::none()).await;
    seed_session(&h, "agent-other", hosted("env-2")).await;
    seed_artifact(&h, "agent-a", "art_1", "first.txt", b"one", 10).await;
    seed_artifact(&h, "agent-a", "art_2", "second.txt", b"two!", 20).await;
    seed_artifact(&h, "agent-other", "art_9", "other.txt", b"hidden", 30).await;
    let base = "/v1/agents/sessions/agent-a/artifacts";

    let (status, page) = send(&h.router, Method::GET, base, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["object"], json!("list"));
    assert_eq!(page["first_id"], json!("art_2"));
    assert_eq!(page["last_id"], json!("art_1"));
    assert_eq!(page["has_more"], json!(false));
    let data = page["data"].as_array().expect("data");
    assert_eq!(data.len(), 2);
    assert_eq!(
        data[0],
        json!({
            "id": "art_2",
            "object": "agent.session.artifact",
            "session_id": "agent-a",
            "environment_id": "env-1",
            "turn_id": "",
            "path": "second.txt",
            "size_bytes": 4,
            "created_at": 20
        })
    );
    assert_eq!(data[1]["id"], json!("art_1"));

    let (status, page) = send(
        &h.router,
        Method::GET,
        &format!("{base}?order=asc&limit=1"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["first_id"], json!("art_1"));
    assert_eq!(page["last_id"], json!("art_1"));
    assert_eq!(page["has_more"], json!(true));

    let (_, page) = send(
        &h.router,
        Method::GET,
        &format!("{base}?order=asc&limit=1&after=art_1"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(page["data"][0]["id"], json!("art_2"));
    assert_eq!(page["has_more"], json!(false));

    let (_, page) = send(
        &h.router,
        Method::GET,
        &format!("{base}?order=desc&limit=1&after=art_2"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(page["data"][0]["id"], json!("art_1"));
    assert_eq!(page["has_more"], json!(false));

    let (_, page) = send(
        &h.router,
        Method::GET,
        &format!("{base}?order=desc&limit=1&after=art_1"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(page["data"], json!([]));
    assert_eq!(page["first_id"], json!(null));
    assert_eq!(page["last_id"], json!(null));
    assert_eq!(page["has_more"], json!(false));

    // environment_id filters against the owning session's projection.
    let (_, matching) = send(
        &h.router,
        Method::GET,
        &format!("{base}?environment_id=env-1"),
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(matching["data"].as_array().expect("data").len(), 2);
    for query in ["environment_id=env-2", "environment_id="] {
        let (status, page) = send(
            &h.router,
            Method::GET,
            &format!("{base}?{query}"),
            None,
            Some(TOKEN),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{query}: {page}");
        assert_eq!(page["data"], json!([]), "{query}");
        assert_eq!(page["first_id"], json!(null), "{query}");
        assert_eq!(page["last_id"], json!(null), "{query}");
        assert_eq!(page["has_more"], json!(false), "{query}");
    }

    let (status, empty) = send(
        &h.router,
        Method::GET,
        "/v1/agents/sessions/agent-empty/artifacts",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert_eq!(empty["object"], json!("list"));
    assert_eq!(empty["data"], json!([]));
    assert_eq!(empty["first_id"], json!(null));
    assert_eq!(empty["last_id"], json!(null));
    assert_eq!(empty["has_more"], json!(false));

    // Unknown or foreign cursors are rejected, not treated as the start.
    for (session, after) in [("agent-a", "art_missing"), ("agent-other", "art_1")] {
        let (status, error) = send(
            &h.router,
            Method::GET,
            &format!("/v1/agents/sessions/{session}/artifacts?after={after}"),
            None,
            Some(TOKEN),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{session}/{after}: {error}"
        );
        assert_eq!(error["error"]["code"], json!("invalid_query"));
        assert_eq!(error["error"]["param"], json!("after"));
    }
}

#[tokio::test]
async fn get_and_delete_use_live_size_and_keep_the_blob() {
    let h = artifact_harness();
    seed_session(&h, "agent-a", hosted("env-1")).await;
    seed_session(&h, "agent-b", EnvironmentRef::none()).await;
    let sha = seed_artifact(&h, "agent-a", "art_1", "notes.bin", b"original", 10).await;
    let artifact_uri = "/v1/agents/sessions/agent-a/artifacts/art_1";

    let (status, artifact) = send(&h.router, Method::GET, artifact_uri, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{artifact}");
    assert_eq!(
        artifact,
        json!({
            "id": "art_1",
            "object": "agent.session.artifact",
            "session_id": "agent-a",
            "environment_id": "env-1",
            "turn_id": "",
            "path": "notes.bin",
            "size_bytes": 8,
            "created_at": 10
        })
    );

    // `size_bytes` is a live blob stat; the metadata row is never rewritten.
    let key = cas_key(&sha).expect("cas key");
    let blob_path = h.blobs_root.path().join(&key);
    std::fs::write(&blob_path, b"a longer live size").expect("mutate blob");
    let (status, live) = send(&h.router, Method::GET, artifact_uri, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{live}");
    assert_eq!(live["size_bytes"], json!(18));
    assert_eq!(live["path"], json!("notes.bin"));
    std::fs::write(&blob_path, b"original").expect("restore blob");

    // Missing rows, foreign artifact ids and cross-session addressing are all
    // an indistinguishable `404 unknown_artifact`.
    for (method, uri) in [
        (
            Method::GET,
            "/v1/agents/sessions/agent-a/artifacts/art_missing".to_owned(),
        ),
        (
            Method::DELETE,
            "/v1/agents/sessions/agent-a/artifacts/art_missing".to_owned(),
        ),
        (
            Method::GET,
            "/v1/agents/sessions/agent-a/artifacts/art_missing/content".to_owned(),
        ),
        (
            Method::GET,
            "/v1/agents/sessions/agent-b/artifacts/art_1".to_owned(),
        ),
        (
            Method::DELETE,
            "/v1/agents/sessions/agent-b/artifacts/art_1".to_owned(),
        ),
        (
            Method::GET,
            "/v1/agents/sessions/agent-b/artifacts/art_1/content".to_owned(),
        ),
    ] {
        let (status, error) = send(&h.router, method.clone(), &uri, None, Some(TOKEN)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {error}");
        assert_eq!(error["error"]["type"], json!("invalid_request_error"));
        assert_eq!(error["error"]["code"], json!("unknown_artifact"));
    }

    let (status, deleted) = send(&h.router, Method::DELETE, artifact_uri, None, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(
        deleted,
        json!({
            "id": "art_1",
            "object": "agent.session.artifact.deleted",
            "deleted": true
        })
    );
    assert!(blob_path.is_file(), "delete must keep the CAS blob");
    for (method, uri) in [
        (Method::GET, artifact_uri.to_owned()),
        (Method::DELETE, artifact_uri.to_owned()),
        (
            Method::GET,
            "/v1/agents/sessions/agent-a/artifacts/art_1/content".to_owned(),
        ),
    ] {
        let (status, error) = send(&h.router, method.clone(), &uri, None, Some(TOKEN)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {error}");
        assert_eq!(error["error"]["code"], json!("unknown_artifact"));
    }
    let (_, page) = send(
        &h.router,
        Method::GET,
        "/v1/agents/sessions/agent-a/artifacts",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(page["data"], json!([]));

    // An unknown session keeps its existing `404 unknown_agent` resource error.
    for (method, uri) in [
        (
            Method::GET,
            "/v1/agents/sessions/ghost/artifacts".to_owned(),
        ),
        (
            Method::GET,
            "/v1/agents/sessions/ghost/artifacts/art_1".to_owned(),
        ),
        (
            Method::DELETE,
            "/v1/agents/sessions/ghost/artifacts/art_1".to_owned(),
        ),
        (
            Method::GET,
            "/v1/agents/sessions/ghost/artifacts/art_1/content".to_owned(),
        ),
    ] {
        let (status, error) = send(&h.router, method.clone(), &uri, None, Some(TOKEN)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {error}");
        assert_eq!(error["error"]["type"], json!("invalid_request_error"));
        assert_eq!(error["error"]["code"], json!("unknown_agent"));
        assert_eq!(error["error"]["details"]["logicalId"], json!("ghost"));
    }
}

#[tokio::test]
async fn content_streams_binary_with_ranges_etags_and_conditional_reads() {
    let h = artifact_harness();
    seed_session(&h, "agent-a", hosted("env-1")).await;
    let content: &[u8] = b"\x00hello\xffworld\n";
    let size = u64::try_from(content.len()).expect("size");
    let sha = seed_artifact(&h, "agent-a", "art_1", "blob.bin", content, 10).await;
    let etag = format!("\"{sha}\"");
    let uri = "/v1/agents/sessions/agent-a/artifacts/art_1/content";

    let full = raw(&h.router, Method::GET, uri, &[]).await;
    assert_eq!(full.status, StatusCode::OK);
    assert_eq!(header(&full, "content-type"), "application/octet-stream");
    assert_eq!(header(&full, "accept-ranges"), "bytes");
    assert_eq!(header(&full, "etag"), etag);
    assert_eq!(header(&full, "content-length"), size.to_string());
    assert!(full.headers.get("content-range").is_none());
    assert_eq!(full.body, content);

    let range = raw(&h.router, Method::GET, uri, &[("range", "bytes=1-5")]).await;
    assert_eq!(range.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(header(&range, "content-range"), format!("bytes 1-5/{size}"));
    assert_eq!(header(&range, "content-length"), "5");
    assert_eq!(header(&range, "etag"), etag);
    assert_eq!(range.body, b"hello");

    let matched = raw(
        &h.router,
        Method::GET,
        uri,
        &[("range", "bytes=1-5"), ("if-range", &etag)],
    )
    .await;
    assert_eq!(matched.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(matched.body, b"hello");
    for validator in [
        "\"different\"",
        &format!("W/{etag}"),
        "Wed, 21 Oct 2015 07:28:00 GMT",
    ] {
        for range in ["bytes=0-0", "bytes=999-"] {
            let result = raw(
                &h.router,
                Method::GET,
                uri,
                &[("range", range), ("if-range", validator)],
            )
            .await;
            assert_eq!(result.status, StatusCode::OK);
            assert_eq!(result.body, content);
            assert!(result.headers.get("content-range").is_none());
        }
    }

    let suffix = raw(&h.router, Method::GET, uri, &[("range", "bytes=-6")]).await;
    assert_eq!(suffix.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        header(&suffix, "content-range"),
        format!("bytes {}-{}/{}", size - 6, size - 1, size)
    );
    assert_eq!(suffix.body, b"world\n");

    let invalid: [Vec<(&str, &str)>; 4] = [
        vec![("range", "bytes=999-1000")],
        vec![("range", "bytes=5-2")],
        vec![("range", "items=0-1")],
        vec![("range", "bytes=0-1"), ("range", "bytes=2-3")],
    ];
    for headers in invalid {
        let response = raw(&h.router, Method::GET, uri, &headers).await;
        assert_eq!(
            response.status,
            StatusCode::RANGE_NOT_SATISFIABLE,
            "{headers:?}"
        );
        let error = raw_json(&response);
        assert_eq!(error["error"]["type"], json!("invalid_request_error"));
        assert_eq!(error["error"]["code"], json!("invalid_range"));
        assert_no_leak(&response, &h);
    }

    let matching: Vec<String> = vec![
        etag.clone(),
        "*".to_owned(),
        format!("W/{etag}"),
        format!("\"other\", {etag}"),
    ];
    for value in &matching {
        let response = raw(&h.router, Method::GET, uri, &[("if-none-match", value)]).await;
        assert_eq!(response.status, StatusCode::NOT_MODIFIED, "{value}");
        assert!(response.body.is_empty(), "{value}");
        assert_eq!(header(&response, "etag"), etag, "{value}");
        assert_eq!(header(&response, "accept-ranges"), "bytes", "{value}");
    }
    let response = raw(
        &h.router,
        Method::GET,
        uri,
        &[("if-none-match", "\"different\"")],
    )
    .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.body, content);
}

#[tokio::test]
async fn missing_blobs_and_store_failures_fail_closed_without_leaking_details() {
    let h = artifact_harness();
    seed_session(&h, "agent-a", hosted("env-1")).await;
    seed_artifact(&h, "agent-a", "art_ok", "ok.bin", b"ok", 10).await;
    let missing_sha = "0".repeat(64);
    seed_row(
        &h,
        "agent-a",
        "art_missing",
        "missing.bin",
        &missing_sha,
        20,
    )
    .await;

    for (method, uri) in [
        (
            Method::GET,
            "/v1/agents/sessions/agent-a/artifacts/art_missing",
        ),
        (
            Method::GET,
            "/v1/agents/sessions/agent-a/artifacts/art_missing/content",
        ),
        (Method::GET, "/v1/agents/sessions/agent-a/artifacts"),
    ] {
        let response = raw(&h.router, method, uri, &[]).await;
        assert_eq!(response.status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        let error = raw_json(&response);
        assert_eq!(error["error"]["type"], json!("api_error"));
        assert_eq!(error["error"]["code"], json!("storage_unavailable"));
        assert_eq!(
            error["error"]["message"],
            json!("artifact storage is unavailable")
        );
        assert_eq!(error["error"]["details"], json!(null));
        assert_eq!(error["error"]["param"], json!(null));
        assert_no_leak(&response, &h);
    }

    // Deleting metadata only needs the row, not the blob.
    let (status, deleted) = send(
        &h.router,
        Method::DELETE,
        "/v1/agents/sessions/agent-a/artifacts/art_missing",
        None,
        Some(TOKEN),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["deleted"], json!(true));
}

#[tokio::test]
async fn conflict_and_size_errors_map_to_http_status_and_codes() {
    let conflict = SwarmError::artifact_conflict().into_response();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let body = axum::body::to_bytes(conflict.into_body(), usize::MAX)
        .await
        .expect("body");
    let error: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(error["error"]["type"], json!("invalid_request_error"));
    assert_eq!(error["error"]["code"], json!("artifact_conflict"));
    assert_eq!(error["error"]["details"], json!(null));

    let too_large = SwarmError::artifact_too_large(1024).into_response();
    assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let body = axum::body::to_bytes(too_large.into_body(), usize::MAX)
        .await
        .expect("body");
    let error: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(error["error"]["type"], json!("invalid_request_error"));
    assert_eq!(error["error"]["code"], json!("request_too_large"));
    assert!(error["error"]["message"]
        .as_str()
        .expect("message")
        .contains("1024"));
    assert_eq!(error["error"]["details"], json!(null));
}
