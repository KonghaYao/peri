//! Upload boundary and idempotency tests.

use std::sync::atomic::Ordering;

use bytes::Bytes;
use futures::stream;
use serde_json::{json, Map, Value};

use super::test_fixture::*;
use crate::artifacts::blob::cas_key;
use crate::artifacts::ArtifactUpload;
use crate::domain::{
    EnvironmentRef, ErrorCode, ErrorKind, ItemOrder, MAX_ARTIFACT_IDEMPOTENCY_KEY_CHARS,
    MAX_ARTIFACT_METADATA_BYTES, MAX_ARTIFACT_NAME_BYTES, MAX_ARTIFACT_SOURCE_CHARS,
};

#[tokio::test]
async fn upload_validates_arguments_bounds_and_body_errors() {
    let fixture = Fixture::with(8, 2_000, 16);
    fixture.session("agent-a", EnvironmentRef::none()).await;

    let mut huge_metadata = Map::new();
    huge_metadata.insert(
        "blob".to_owned(),
        Value::String("x".repeat(MAX_ARTIFACT_METADATA_BYTES)),
    );
    let mut nul_key = upload("key");
    nul_key
        .metadata
        .insert("nested".into(), json!([{"bad\0key": 1}]));
    let mut nul_value = upload("value");
    nul_value
        .metadata
        .insert("nested".into(), json!([{"value": "a\0b"}]));
    let cases = [
        (nul_key, "metadata"),
        (nul_value, "metadata"),
        (upload(""), "name"),
        (upload(&"n".repeat(MAX_ARTIFACT_NAME_BYTES + 1)), "name"),
        (upload("bad\nname"), "name"),
        (
            ArtifactUpload::new("x".to_owned(), Some(String::new()), Map::new(), None),
            "source",
        ),
        (
            ArtifactUpload::new(
                "x".to_owned(),
                Some("s".repeat(MAX_ARTIFACT_SOURCE_CHARS + 1)),
                Map::new(),
                None,
            ),
            "source",
        ),
        (
            ArtifactUpload::new(
                "x".to_owned(),
                Some("bad\u{7f}source".to_owned()),
                Map::new(),
                None,
            ),
            "source",
        ),
        (
            ArtifactUpload::new("x".to_owned(), None, Map::new(), Some(String::new())),
            "idempotency_key",
        ),
        (
            ArtifactUpload::new(
                "x".to_owned(),
                None,
                Map::new(),
                Some("k".repeat(MAX_ARTIFACT_IDEMPOTENCY_KEY_CHARS + 1)),
            ),
            "idempotency_key",
        ),
        (
            ArtifactUpload::new(
                "x".to_owned(),
                None,
                Map::new(),
                Some("bad\nkey".to_owned()),
            ),
            "idempotency_key",
        ),
        (
            ArtifactUpload::new("x".to_owned(), None, huge_metadata, None),
            "metadata",
        ),
    ];
    for (invalid, field) in cases {
        let error = run_upload(&fixture.service, "agent-a", &invalid, b"ok")
            .await
            .expect_err("invalid upload");
        assert_error(&error, ErrorKind::BadRequest, ErrorCode::InvalidInput);
        assert_eq!(error.details()["field"], json!(field));
    }

    let too_large = run_upload(
        &fixture.service,
        "agent-a",
        &upload("big.txt"),
        b"0123456789abcdefg",
    )
    .await
    .expect_err("body over the configured limit");
    assert_error(
        &too_large,
        ErrorKind::PayloadTooLarge,
        ErrorCode::RequestTooLarge,
    );
    assert!(
        too_large.message().contains("16"),
        "{}",
        too_large.message()
    );
    assert_eq!(fixture.staged_files(), 0);
    assert_eq!(fixture.blobs.write_calls.load(Ordering::SeqCst), 0);

    let broken: futures::stream::Iter<std::vec::IntoIter<Result<Bytes, std::io::Error>>> =
        stream::iter(vec![Err(std::io::Error::other("body failed"))]);
    let error = fixture
        .service
        .upload(&logical("agent-a"), &upload("broken.txt"), broken)
        .await
        .expect_err("body read error");
    assert_error(&error, ErrorKind::BadRequest, ErrorCode::InvalidInput);
    assert_eq!(fixture.staged_files(), 0);

    // The instance limit is 16 bytes, so the 6-byte body below succeeds.
    let outcome = run_upload(&fixture.service, "agent-a", &upload("small.txt"), b"12345")
        .await
        .expect("within limit");
    assert_eq!(outcome.artifact.size_bytes, 5);
}

#[tokio::test]
async fn upload_idempotency_replays_and_conflicts_without_deleting_blobs() {
    let fixture = Fixture::new();
    fixture.session("agent-a", EnvironmentRef::none()).await;
    let metadata = Map::from_iter([("kind".to_owned(), json!("report"))]);
    let definition = ArtifactUpload::new(
        "report.bin".to_owned(),
        Some("turn_output".to_owned()),
        metadata.clone(),
        Some("idem-1".to_owned()),
    );
    let first = run_upload(&fixture.service, "agent-a", &definition, b"payload")
        .await
        .expect("first upload");
    assert!(!first.replayed);
    let sha = sha_hex(b"payload");
    let key = cas_key(&sha).expect("cas key");
    let stored = fixture
        .stored("agent-a", &first.artifact.id)
        .await
        .expect("stored row");
    assert_eq!(stored.name, "report.bin");
    assert_eq!(stored.source, "turn_output");
    assert_eq!(stored.metadata, metadata);
    assert_eq!(stored.idempotency_key.as_deref(), Some("idem-1"));
    assert_eq!(stored.sha256, sha);
    assert_eq!(stored.expires_at, None);

    let replay = run_upload(&fixture.service, "agent-a", &definition, b"payload")
        .await
        .expect("replay");
    assert!(replay.replayed);
    assert_eq!(replay.artifact, first.artifact);
    assert_eq!(fixture.blobs.write_calls.load(Ordering::SeqCst), 1);

    let changed_name = ArtifactUpload::new(
        "other.bin".to_owned(),
        Some("turn_output".to_owned()),
        metadata.clone(),
        Some("idem-1".to_owned()),
    );
    let conflict = run_upload(&fixture.service, "agent-a", &changed_name, b"payload")
        .await
        .expect_err("definition conflict");
    assert_error(&conflict, ErrorKind::Conflict, ErrorCode::ArtifactConflict);
    assert_eq!(fixture.staged_files(), 0);

    let conflict = run_upload(&fixture.service, "agent-a", &definition, b"different")
        .await
        .expect_err("content conflict");
    assert_error(&conflict, ErrorKind::Conflict, ErrorCode::ArtifactConflict);
    assert_eq!(fixture.staged_files(), 0);

    let other = ArtifactUpload::new(
        "report.bin".to_owned(),
        Some("turn_output".to_owned()),
        metadata,
        Some("idem-2".to_owned()),
    );
    let second = run_upload(&fixture.service, "agent-a", &other, b"payload")
        .await
        .expect("second row shares the blob");
    assert!(!second.replayed);
    assert_ne!(second.artifact.id, first.artifact.id);
    assert_eq!(fixture.blobs.write_calls.load(Ordering::SeqCst), 1);
    let page = fixture
        .service
        .list(&logical("agent-a"), &window(ItemOrder::Asc, None, 20, None))
        .await
        .expect("two rows");
    assert_eq!(page.data.len(), 2);

    fixture
        .service
        .delete(&logical("agent-a"), &first.artifact.id)
        .await
        .expect("delete one row");
    assert!(fixture.blobs.contains(&key));
    assert_eq!(fixture.blobs.delete_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        collect(
            fixture
                .service
                .open_content(&logical("agent-a"), &second.artifact.id, None)
                .await
                .expect("shared blob remains")
        )
        .await,
        b"payload"
    );

    let empty = run_upload(&fixture.service, "agent-a", &upload("empty.bin"), b"")
        .await
        .expect("zero-byte upload");
    assert_eq!(empty.artifact.size_bytes, 0);
    let empty_sha = sha_hex(b"");
    let empty_key = cas_key(&empty_sha).expect("empty cas key");
    assert!(fixture.blobs.contains(&empty_key));
    assert_eq!(
        fixture
            .service
            .content_head(&logical("agent-a"), &empty.artifact.id)
            .await
            .expect("empty head")
            .size,
        0
    );
}

#[tokio::test]
async fn artifact_ids_are_unique_across_sessions() {
    use crate::store::{ArtifactStore, StoreError};
    let fixture = Fixture::new();
    for id in ["agent-a", "agent-b"] {
        fixture.session(id, EnvironmentRef::none()).await;
    }
    let sha = seed_blob(&fixture, b"body");
    fixture
        .artifact(row("agent-a", "art_shared", "a", &sha, 10))
        .await;
    let result = fixture
        .store
        .create_artifact("root-agent-b", row("agent-b", "art_shared", "b", &sha, 11))
        .await;
    assert!(matches!(result, Err(StoreError::Conflict(_))));
    assert!(fixture.stored("agent-b", "art_shared").await.is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn staging_is_private_before_publication() {
    use std::os::unix::fs::PermissionsExt;
    let mut fixture = Fixture::new();
    let dir = fixture.staging.path().join("new");
    fixture.service.staging_dir = dir.clone();
    let staged = fixture
        .service
        .stage_body(stream::iter([Ok(Bytes::from_static(b"private"))]))
        .await
        .expect("stage");
    for path in [&dir, &staged.path] {
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
}

#[tokio::test]
async fn upload_pins_the_session_and_rechecks_a_replay_deleted_while_staging() {
    use crate::store::{StoreError, SwarmStore};
    let fixture = Fixture::new();
    fixture.session("agent-a", EnvironmentRef::none()).await;
    let id = logical("agent-a");
    let definition = ArtifactUpload::new("file".into(), None, Map::new(), Some("key".into()));
    let first = run_upload(&fixture.service, "agent-a", &definition, b"data")
        .await
        .unwrap();
    let chunks = stream::once(async {
        assert!(matches!(
            fixture.store.swarm_delete_session("agent-a").await,
            Err(StoreError::Conflict(_))
        ));
        fixture
            .service
            .delete(&id, &first.artifact.id)
            .await
            .unwrap();
        Ok(Bytes::from_static(b"data"))
    });
    let next = fixture
        .service
        .upload(&id, &definition, chunks)
        .await
        .unwrap();
    assert!(!next.replayed);
    assert_ne!(next.artifact.id, first.artifact.id);
    assert_eq!(fixture.staged_files(), 0);
    fixture.store.swarm_delete_session("agent-a").await.unwrap();
}

#[tokio::test]
async fn cancelling_an_upload_releases_the_workspace_and_staging_file() {
    use crate::store::SwarmStore;
    let fixture = Fixture::new();
    fixture.session("agent-a", EnvironmentRef::none()).await;
    let id = logical("agent-a");
    let definition = upload("file");
    let (ready, wait) = tokio::sync::oneshot::channel();
    let chunks = stream::once(async move {
        ready.send(()).unwrap();
        std::future::pending().await
    });
    tokio::select! {
        result = fixture.service.upload(&id, &definition, chunks) => panic!("unexpected upload: {result:?}"),
        result = wait => result.unwrap(),
    }
    assert_eq!(fixture.staged_files(), 0);
    fixture.store.swarm_delete_session("agent-a").await.unwrap();
}

#[tokio::test]
async fn vault_delete_can_retry_after_workspace_readers_leave() {
    use crate::domain::SessionState::{Idle, VaultMutating};
    use crate::store::{ArtifactStore, SwarmStore, VaultStore};
    let fixture = Fixture::new();
    let store = &fixture.store;
    let row = session_row("agent-a", hosted("env-vault"));
    store.swarm_upsert_session(row.clone()).await.unwrap();
    let read = || store.lock_artifact_session(&row.logical_id, &row.root_session_id);
    let guard = read().await.unwrap();
    assert_eq!(
        store
            .transition_vault_state(&row, &[Idle], VaultMutating)
            .await,
        Err(crate::vaults::VaultError::Conflict)
    );
    drop(guard);
    assert!(store
        .transition_vault_state(&row, &[Idle], VaultMutating)
        .await
        .unwrap());
    assert!(matches!(
        read().await,
        Err(crate::store::StoreError::NotFound(_))
    ));
    store.delete_mounted_session(&row).await.unwrap();
    assert!(store
        .swarm_get_session(&row.logical_id)
        .await
        .unwrap()
        .is_none());
}
