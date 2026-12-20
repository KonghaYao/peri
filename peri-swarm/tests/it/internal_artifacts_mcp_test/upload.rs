//! `upload_artifact` end-to-end over `type=none` sessions.

use std::path::Path;

use peri_swarm::domain::MAX_ARTIFACT_METADATA_BYTES;
use sha2::{Digest, Sha256};

use super::*;

fn write_file(cwd: &Path, relative: &str, content: &[u8]) {
    let path = cwd.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("parent dirs");
    }
    std::fs::write(path, content).expect("write file");
}

pub(super) async fn artifact_list(h: &Harness, session: &str) -> Vec<Value> {
    let (status, body) = rest_get(h, &format!("/v1/agents/sessions/{session}/artifacts")).await;
    assert_eq!(status, StatusCode::OK);
    let value: Value = serde_json::from_slice(&body).expect("list json");
    value["data"].as_array().cloned().unwrap_or_default()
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

pub(super) fn success_result(response: &Raw) -> Value {
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let body = response.json();
    let result = &body["result"];
    assert_eq!(result["resultType"], json!("complete"), "{body}");
    assert_eq!(result["isError"], json!(false), "{body}");
    let content = result["content"][0]["text"].as_str().expect("text content");
    assert!(!content.is_empty());
    assert_eq!(result["content"][0]["type"], json!("text"));
    result["structuredContent"].clone()
}

#[tokio::test]
async fn upload_artifact_streams_a_none_session_file_into_a_visible_artifact() {
    let h = harness();
    let cwd = seed_none_session(&h, "agent-a").await;
    let content = b"hello artifact";
    write_file(&cwd, "sub/report.txt", content);
    let token = token_for(&h, "agent-a");

    let response = tool_call(&h, token.as_str(), json!({"path": "sub/report.txt"})).await;
    assert_no_leak(&response, &h, Some(token.as_str()));
    let artifact = success_result(&response);
    assert_eq!(artifact["object"], json!("agent.session.artifact"));
    assert_eq!(artifact["session_id"], json!("agent-a"));
    assert_eq!(artifact["environment_id"], json!(""));
    assert_eq!(artifact["turn_id"], json!(""));
    assert_eq!(artifact["path"], json!("report.txt"));
    assert_eq!(artifact["size_bytes"], json!(content.len()));
    assert_eq!(artifact["replayed"], json!(false));
    let id = artifact["id"].as_str().expect("artifact id");
    assert!(id.starts_with("art_"), "{id}");
    assert!(artifact["created_at"]
        .as_i64()
        .is_some_and(|created| created > 0));

    let row = h
        .store
        .swarm_artifacts()
        .expect("artifact port")
        .get_artifact("agent-a", id)
        .await
        .expect("row lookup")
        .expect("artifact row");
    assert_eq!(row.name, "report.txt");
    assert_eq!(row.source, "upload");
    assert!(row.metadata.is_empty());
    assert!(row.idempotency_key.is_none());
    assert_eq!(row.sha256, sha_hex(content));

    // The REST surface backed by the same ArtifactService sees the artifact.
    let listed = artifact_list(&h, "agent-a").await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["id"], json!(id));
    assert_eq!(listed[0]["path"], json!("report.txt"));
    let (status, body) = rest_get(&h, &format!("/v1/agents/sessions/agent-a/artifacts/{id}")).await;
    assert_eq!(status, StatusCode::OK);
    let fetched: Value = serde_json::from_slice(&body).expect("artifact json");
    assert_eq!(fetched["id"], json!(id));
    assert_eq!(fetched["size_bytes"], json!(content.len()));
    let (status, body) = rest_get(
        &h,
        &format!("/v1/agents/sessions/agent-a/artifacts/{id}/content"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, content);
}

#[tokio::test]
async fn explicit_name_source_metadata_and_idempotency_are_recorded() {
    let h = harness();
    let cwd = seed_none_session(&h, "agent-a").await;
    write_file(&cwd, "notes/a.txt", b"notes");
    let token = token_for(&h, "agent-a");

    let response = tool_call(
        &h,
        token.as_str(),
        json!({
            "path": "notes/a.txt",
            "name": "renamed.bin",
            "source": "tool",
            "metadata": {"kind": "report", "n": 2},
            "idempotency_key": "first-key",
        }),
    )
    .await;
    assert_no_leak(&response, &h, Some(token.as_str()));
    let artifact = success_result(&response);
    assert_eq!(artifact["path"], json!("renamed.bin"));
    assert_eq!(artifact["replayed"], json!(false));
    let id = artifact["id"].as_str().expect("id");
    let row = h
        .store
        .swarm_artifacts()
        .expect("artifact port")
        .get_artifact("agent-a", id)
        .await
        .expect("row lookup")
        .expect("artifact row");
    assert_eq!(row.name, "renamed.bin");
    assert_eq!(row.source, "tool");
    assert_eq!(row.metadata.get("kind"), Some(&json!("report")));
    assert_eq!(row.metadata.get("n"), Some(&json!(2)));
    assert_eq!(row.idempotency_key.as_deref(), Some("first-key"));
}

#[tokio::test]
async fn metadata_source_name_and_idempotency_bounds_are_enforced() {
    let h = harness();
    let cwd = seed_none_session(&h, "agent-a").await;
    write_file(&cwd, "bounds.txt", b"x");
    let token = token_for(&h, "agent-a");

    // Exact upper bounds are accepted.
    let mut exact_metadata = serde_json::Map::new();
    let empty_metadata =
        serde_json::Map::from_iter([("k".to_owned(), Value::String(String::new()))]);
    let overhead = serde_json::to_vec(&empty_metadata).expect("encode").len();
    exact_metadata.insert(
        "k".to_owned(),
        Value::String("x".repeat(MAX_ARTIFACT_METADATA_BYTES - overhead)),
    );
    assert_eq!(
        serde_json::to_vec(&exact_metadata).expect("encode").len(),
        MAX_ARTIFACT_METADATA_BYTES
    );
    let long_source = "s".repeat(64);
    let long_key = "k".repeat(128);
    let long_name = "n".repeat(255);
    let response = tool_call(
        &h,
        token.as_str(),
        json!({
            "path": "bounds.txt",
            "name": long_name.clone(),
            "source": long_source.clone(),
            "metadata": exact_metadata,
            "idempotency_key": long_key.clone(),
        }),
    )
    .await;
    let artifact = success_result(&response);
    let id = artifact["id"].as_str().expect("id");
    let row = h
        .store
        .swarm_artifacts()
        .expect("artifact port")
        .get_artifact("agent-a", id)
        .await
        .expect("row lookup")
        .expect("artifact row");
    assert_eq!(row.name, long_name);
    assert_eq!(row.source, long_source);
    assert_eq!(row.idempotency_key.as_deref(), Some(long_key.as_str()));
    assert_eq!(
        serde_json::to_vec(&row.metadata).expect("encode").len(),
        MAX_ARTIFACT_METADATA_BYTES
    );

    // One byte/pair/count over each bound is a stated tool error.
    let mut over_metadata = serde_json::Map::new();
    over_metadata.insert(
        "k".to_owned(),
        Value::String("x".repeat(MAX_ARTIFACT_METADATA_BYTES - overhead + 1)),
    );
    let long_basename = format!("{}.txt", "é".repeat(128));
    let cases = [
        json!({"path": "bounds.txt", "name": "n".repeat(256)}),
        json!({"path": "bounds.txt", "name": ""}),
        json!({"path": "bounds.txt", "name": "bad\nname"}),
        json!({"path": "bounds.txt", "source": "s".repeat(65)}),
        json!({"path": "bounds.txt", "source": ""}),
        json!({"path": "bounds.txt", "source": "bad\u{1}source"}),
        json!({"path": "bounds.txt", "metadata": over_metadata}),
        json!({"path": "bounds.txt", "idempotency_key": "k".repeat(129)}),
        json!({"path": "bounds.txt", "idempotency_key": ""}),
        json!({"path": "bounds.txt", "idempotency_key": "bad\nkey"}),
        json!({"path": long_basename}),
    ];
    for arguments in cases {
        let response = tool_call(&h, token.as_str(), arguments.clone()).await;
        assert_tool_error(&response, "invalid_input");
        assert_no_leak(&response, &h, Some(token.as_str()));
    }
    assert_eq!(artifact_list(&h, "agent-a").await.len(), 1);
}

#[tokio::test]
async fn idempotency_key_replays_and_conflicts() {
    let h = harness();
    let cwd = seed_none_session(&h, "agent-a").await;
    write_file(&cwd, "data.txt", b"first");
    let token = token_for(&h, "agent-a");
    let arguments = json!({
        "path": "data.txt",
        "metadata": {"revision": "1"},
        "idempotency_key": "idem-1",
    });

    let first = success_result(&tool_call(&h, token.as_str(), arguments.clone()).await);
    let first_id = first["id"].as_str().expect("id").to_owned();
    assert_eq!(first["replayed"], json!(false));

    let replay = success_result(&tool_call(&h, token.as_str(), arguments.clone()).await);
    assert_eq!(replay["id"], json!(first_id));
    assert_eq!(replay["replayed"], json!(true));
    assert_eq!(artifact_list(&h, "agent-a").await.len(), 1);

    // Same key, different content.
    write_file(&cwd, "data.txt", b"second");
    let conflict = tool_call(&h, token.as_str(), arguments.clone()).await;
    assert_tool_error(&conflict, "artifact_conflict");
    assert_no_leak(&conflict, &h, Some(token.as_str()));

    // Same key, same content, different definition (metadata or name).
    write_file(&cwd, "data.txt", b"first");
    let changed_metadata = json!({
        "path": "data.txt",
        "metadata": {"revision": "2"},
        "idempotency_key": "idem-1",
    });
    assert_tool_error(
        &tool_call(&h, token.as_str(), changed_metadata).await,
        "artifact_conflict",
    );
    let changed_name = json!({
        "path": "data.txt",
        "name": "other.txt",
        "metadata": {"revision": "1"},
        "idempotency_key": "idem-1",
    });
    assert_tool_error(
        &tool_call(&h, token.as_str(), changed_name).await,
        "artifact_conflict",
    );

    // Another key creates a new artifact.
    let other_key = json!({
        "path": "data.txt",
        "metadata": {"revision": "1"},
        "idempotency_key": "idem-2",
    });
    let created = success_result(&tool_call(&h, token.as_str(), other_key).await);
    assert_eq!(created["replayed"], json!(false));
    assert_ne!(created["id"], json!(first_id));
    assert_eq!(artifact_list(&h, "agent-a").await.len(), 2);
}

#[tokio::test]
async fn unknown_arguments_do_not_create_artifacts() {
    let h = harness();
    let cwd = seed_none_session(&h, "agent-a").await;
    write_file(&cwd, "file.txt", b"body");
    let token = token_for(&h, "agent-a");

    for arguments in [
        json!({"path": "file.txt", "session_id": "agent-b"}),
        json!({"path": "file.txt", "logical_id": "agent-b"}),
        json!({"path": "file.txt", "content": "evil"}),
    ] {
        let response = tool_call(&h, token.as_str(), arguments).await;
        assert_rpc_error(&response, -32602);
        assert_no_leak(&response, &h, Some(token.as_str()));
    }
    assert!(artifact_list(&h, "agent-a").await.is_empty());
}

#[tokio::test]
async fn unsafe_or_invalid_paths_are_rejected_without_leaking_paths() {
    let h = harness();
    let cwd = seed_none_session(&h, "agent-a").await;
    write_file(&cwd, "inside.txt", b"inside");
    write_file(&cwd, "dir/file.txt", b"nested");
    let token = token_for(&h, "agent-a");

    let too_long = "a".repeat(4097);
    let cases = [
        json!({"path": "/inside.txt"}),
        json!({"path": "../outside.txt"}),
        json!({"path": "dir/../inside.txt"}),
        json!({"path": "./inside.txt"}),
        json!({"path": "dir//file.txt"}),
        json!({"path": "dir\\file.txt"}),
        json!({"path": "dir/"}),
        json!({"path": "inside.txt\u{0}"}),
        json!({"path": "line\nbreak"}),
        json!({"path": ""}),
        json!({"path": too_long}),
        json!({"path": "dir"}),
        json!({"path": "missing.txt"}),
    ];
    for arguments in cases {
        let response = tool_call(&h, token.as_str(), arguments.clone()).await;
        assert_tool_error(&response, "invalid_input");
        assert_no_leak(&response, &h, Some(token.as_str()));
    }
    assert!(artifact_list(&h, "agent-a").await.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_in_the_path_are_rejected() {
    use std::os::unix::fs::symlink;

    let h = harness();
    let cwd = seed_none_session(&h, "agent-a").await;
    write_file(&cwd, "inside.txt", b"inside");
    let outside = tempfile::tempdir().expect("outside");
    let outside_file = outside.path().join("secret.txt");
    std::fs::write(&outside_file, b"secret").expect("outside file");
    symlink(&outside_file, cwd.join("link.txt")).expect("file symlink");
    symlink(outside.path(), cwd.join("linkdir")).expect("dir symlink");
    symlink(cwd.join("inside.txt"), cwd.join("inside-link.txt")).expect("inside symlink");
    let token = token_for(&h, "agent-a");

    for path in ["link.txt", "linkdir/secret.txt", "inside-link.txt"] {
        let response = tool_call(&h, token.as_str(), json!({"path": path})).await;
        assert_tool_error(&response, "invalid_input");
        assert_no_leak(&response, &h, Some(token.as_str()));
    }
    assert!(artifact_list(&h, "agent-a").await.is_empty());
}

#[tokio::test]
async fn unknown_sessions_fail_clearly() {
    let h = harness();
    seed_none_session(&h, "agent-a").await;

    let ghost_token = token_for(&h, "ghost");
    let ghost = tool_call(&h, ghost_token.as_str(), json!({"path": "a.txt"})).await;
    assert_tool_error(&ghost, "unknown_agent");
    assert_no_leak(&ghost, &h, Some(ghost_token.as_str()));
}

#[tokio::test]
async fn artifact_too_large_maps_to_a_tool_error() {
    let h = harness_with_max_bytes(4);
    let cwd = seed_none_session(&h, "agent-a").await;
    write_file(&cwd, "big.bin", b"12345");
    write_file(&cwd, "ok.bin", b"1234");
    let token = token_for(&h, "agent-a");

    let response = tool_call(&h, token.as_str(), json!({"path": "big.bin"})).await;
    let body = assert_tool_error(&response, "request_too_large");
    let message = body["result"]["structuredContent"]["error"]["message"]
        .as_str()
        .expect("message");
    assert!(message.contains('4'), "{message}");
    assert_no_leak(&response, &h, Some(token.as_str()));
    assert!(artifact_list(&h, "agent-a").await.is_empty());

    let ok = success_result(&tool_call(&h, token.as_str(), json!({"path": "ok.bin"})).await);
    assert_eq!(ok["size_bytes"], json!(4));
    assert_eq!(ok["path"], json!("ok.bin"));
}

#[tokio::test]
async fn reused_logical_id_rejects_the_deleted_roots_token() {
    let h = harness();
    let cwd = seed_none_session(&h, "agent-a").await;
    let old = token_for(&h, "agent-a");
    h.store.swarm_delete_session("agent-a").await.unwrap();
    let mut successor = session_row("agent-a", cwd.to_str().unwrap(), EnvironmentRef::none());
    successor.root_session_id = "replacement".into();
    h.store.swarm_upsert_session(successor).await.unwrap();
    write_file(&cwd, "report", b"new session");
    let args = json!({"path":"report"});
    let rejected = tool_call(&h, old.as_str(), args.clone()).await;
    assert_tool_error(&rejected, "unknown_agent");
    assert!(artifact_list(&h, "agent-a").await.is_empty());
    let current = h.key.mint(&logical_id("agent-a"), "replacement");
    let result = tool_call(&h, current.as_str(), args).await;
    assert_eq!(success_result(&result)["size_bytes"], 11);
}
