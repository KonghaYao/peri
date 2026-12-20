//! Happy-path service tests: upload projection, pagination, environment
//! filtering, not-found discrimination and bounded live stats.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use bytes::Bytes;
use serde_json::json;

use super::test_fixture::*;
use crate::artifacts::blob::{cas_key, BlobRange};
use crate::artifacts::ArtifactHead;
use crate::domain::{
    EnvironmentKind, EnvironmentRef, ErrorCode, ErrorKind, ItemOrder, ARTIFACT_ID_PREFIX,
    ARTIFACT_OBJECT,
};

#[tokio::test]
async fn upload_round_trip_reads_live_stat_and_delete_keeps_the_blob() {
    let fixture = Fixture::new();
    fixture.session("agent-a", hosted("env-1")).await;
    let body = b"hello world";
    let outcome = run_upload(&fixture.service, "agent-a", &upload("notes.txt"), body)
        .await
        .expect("upload");
    assert!(!outcome.replayed);
    let artifact = outcome.artifact.clone();
    assert!(
        artifact.id.starts_with(ARTIFACT_ID_PREFIX),
        "{}",
        artifact.id
    );
    assert_eq!(artifact.object, ARTIFACT_OBJECT);
    assert_eq!(artifact.session_id, "agent-a");
    assert_eq!(artifact.environment_id, "env-1");
    assert_eq!(artifact.turn_id, "");
    assert_eq!(artifact.path, "notes.txt");
    assert_eq!(artifact.size_bytes, body.len() as i64);
    assert!(artifact.created_at > 0);
    assert_eq!(fixture.staged_files(), 0, "staging file must be removed");

    let sha = sha_hex(body);
    let key = cas_key(&sha).expect("cas key");
    assert!(fixture.blobs.contains(&key));
    assert_eq!(fixture.blobs.write_calls.load(Ordering::SeqCst), 1);

    let read = fixture
        .service
        .get(&logical("agent-a"), &artifact.id)
        .await
        .expect("get");
    assert_eq!(read, artifact);

    let head = fixture
        .service
        .content_head(&logical("agent-a"), &artifact.id)
        .await
        .expect("head");
    assert_eq!(
        head,
        ArtifactHead {
            sha256: sha.clone(),
            size: body.len() as u64
        }
    );
    assert_eq!(
        collect(
            fixture
                .service
                .open_content(&logical("agent-a"), &artifact.id, None)
                .await
                .expect("open")
        )
        .await,
        body
    );
    assert_eq!(
        collect(
            fixture
                .service
                .open_content(
                    &logical("agent-a"),
                    &artifact.id,
                    Some(BlobRange {
                        offset: 6,
                        length: 5
                    })
                )
                .await
                .expect("range open")
        )
        .await,
        b"world"
    );

    let page = fixture
        .service
        .list(
            &logical("agent-a"),
            &window(ItemOrder::Desc, None, 20, None),
        )
        .await
        .expect("list");
    assert_eq!(page.object, "list");
    assert_eq!(page.data, vec![artifact.clone()]);
    assert_eq!(page.first_id.as_deref(), Some(artifact.id.as_str()));
    assert_eq!(page.last_id.as_deref(), Some(artifact.id.as_str()));
    assert!(!page.has_more);

    // Size is read from the live blob store on every projection; no metadata
    // row column is updated when the blob changes.
    fixture.blobs.put(&key, Bytes::from(vec![b'x'; 32]));
    let live = fixture
        .service
        .get(&logical("agent-a"), &artifact.id)
        .await
        .expect("live stat");
    assert_eq!(live.size_bytes, 32);
    let head = fixture
        .service
        .content_head(&logical("agent-a"), &artifact.id)
        .await
        .expect("live head");
    assert_eq!(head.size, 32);
    let page = fixture
        .service
        .list(
            &logical("agent-a"),
            &window(ItemOrder::Desc, None, 20, None),
        )
        .await
        .expect("live list");
    assert_eq!(page.data[0].size_bytes, 32);
    let stored = fixture
        .stored("agent-a", &artifact.id)
        .await
        .expect("row stays");
    assert_eq!(stored.sha256, sha);
    assert_eq!(stored.name, "notes.txt");

    let deleted = fixture
        .service
        .delete(&logical("agent-a"), &artifact.id)
        .await
        .expect("delete");
    assert_eq!(deleted.id, artifact.id);
    assert_eq!(deleted.object, "agent.session.artifact.deleted");
    assert!(deleted.deleted);
    assert!(
        fixture.blobs.contains(&key),
        "delete must not remove the CAS blob"
    );
    assert_eq!(fixture.blobs.delete_calls.load(Ordering::SeqCst), 0);

    for error in [
        fixture
            .service
            .get(&logical("agent-a"), &artifact.id)
            .await
            .expect_err("get after delete"),
        fixture
            .service
            .delete(&logical("agent-a"), &artifact.id)
            .await
            .expect_err("delete after delete"),
        fixture
            .service
            .content_head(&logical("agent-a"), &artifact.id)
            .await
            .expect_err("head after delete"),
    ] {
        assert_error(&error, ErrorKind::NotFound, ErrorCode::UnknownArtifact);
    }
    let page = fixture
        .service
        .list(
            &logical("agent-a"),
            &window(ItemOrder::Desc, None, 20, None),
        )
        .await
        .expect("empty list");
    assert!(page.data.is_empty());
    assert_eq!(page.first_id, None);
    assert_eq!(page.last_id, None);
    assert!(!page.has_more);
}

#[tokio::test]
async fn list_paginates_by_created_at_and_artifact_id_in_both_orders() {
    let fixture = Fixture::new();
    fixture.session("agent-a", EnvironmentRef::none()).await;
    let mut rows = Vec::new();
    for (id, created_at, content) in [
        ("art_a", 100, b"a".as_slice()),
        ("art_b", 200, b"bb".as_slice()),
        ("art_c", 200, b"ccc".as_slice()),
        ("art_d", 300, b"dddd".as_slice()),
    ] {
        let sha = seed_blob(&fixture, content);
        let row = row("agent-a", id, &format!("{id}.txt"), &sha, created_at);
        fixture.artifact(row.clone()).await;
        rows.push((id, row, content.len() as i64));
    }
    let sizes: HashMap<&str, i64> = rows.iter().map(|(id, _, size)| (*id, *size)).collect();

    let first = fixture
        .service
        .list(&logical("agent-a"), &window(ItemOrder::Desc, None, 2, None))
        .await
        .expect("desc page 1");
    let ids: Vec<&str> = first.data.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, vec!["art_d", "art_c"]);
    assert!(first.has_more);
    assert_eq!(first.first_id.as_deref(), Some("art_d"));
    assert_eq!(first.last_id.as_deref(), Some("art_c"));
    assert_eq!(first.data[0].size_bytes, sizes["art_d"]);
    assert_eq!(first.data[0].environment_id, "");

    let second = fixture
        .service
        .list(
            &logical("agent-a"),
            &window(ItemOrder::Desc, Some("art_c"), 2, None),
        )
        .await
        .expect("desc page 2");
    let ids: Vec<&str> = second.data.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, vec!["art_b", "art_a"]);
    assert!(!second.has_more);

    let asc_first = fixture
        .service
        .list(&logical("agent-a"), &window(ItemOrder::Asc, None, 2, None))
        .await
        .expect("asc page 1");
    let ids: Vec<&str> = asc_first.data.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, vec!["art_a", "art_b"]);
    assert!(asc_first.has_more);

    let asc_second = fixture
        .service
        .list(
            &logical("agent-a"),
            &window(ItemOrder::Asc, Some("art_b"), 2, None),
        )
        .await
        .expect("asc page 2");
    let ids: Vec<&str> = asc_second
        .data
        .iter()
        .map(|item| item.id.as_str())
        .collect();
    assert_eq!(ids, vec!["art_c", "art_d"]);
    assert!(!asc_second.has_more);

    let exact = fixture
        .service
        .list(&logical("agent-a"), &window(ItemOrder::Asc, None, 4, None))
        .await
        .expect("exact limit");
    assert_eq!(exact.data.len(), 4);
    assert!(!exact.has_more);

    for limit in [0, 101] {
        let error = fixture
            .service
            .list(
                &logical("agent-a"),
                &window(ItemOrder::Asc, None, limit, None),
            )
            .await
            .expect_err("invalid limit");
        assert_error(&error, ErrorKind::BadRequest, ErrorCode::InvalidQuery);
    }
    let error = fixture
        .service
        .list(
            &logical("agent-a"),
            &window(ItemOrder::Desc, Some("art_missing"), 2, None),
        )
        .await
        .expect_err("unknown cursor");
    assert_error(&error, ErrorKind::BadRequest, ErrorCode::InvalidQuery);
    assert_eq!(error.details()["field"], json!("after"));

    // A cursor belonging to another session is not a cursor of this session.
    fixture.session("agent-b", EnvironmentRef::none()).await;
    let error = fixture
        .service
        .list(
            &logical("agent-b"),
            &window(ItemOrder::Desc, Some("art_a"), 2, None),
        )
        .await
        .expect_err("foreign cursor");
    assert_error(&error, ErrorKind::BadRequest, ErrorCode::InvalidQuery);

    let empty = fixture
        .service
        .list(
            &logical("agent-b"),
            &window(ItemOrder::Desc, None, 20, None),
        )
        .await
        .expect("empty page");
    assert!(empty.data.is_empty());
    assert_eq!(empty.first_id, None);
    assert_eq!(empty.last_id, None);
    assert!(!empty.has_more);
    assert_eq!(empty.object, "list");
}

#[tokio::test]
async fn environment_filter_matches_the_session_projection_without_stat() {
    let fixture = Fixture::new();
    fixture.session("hosted", hosted("env-1")).await;
    let sha = seed_blob(&fixture, b"hosted");
    fixture
        .artifact(row("hosted", "art_h", "h.txt", &sha, 10))
        .await;

    let matching = fixture
        .service
        .list(
            &logical("hosted"),
            &window(ItemOrder::Desc, None, 20, Some("env-1")),
        )
        .await
        .expect("matching environment");
    assert_eq!(matching.data.len(), 1);
    assert_eq!(matching.data[0].environment_id, "env-1");

    let stat_calls = fixture.blobs.stat_calls.load(Ordering::SeqCst);
    for filter in ["env-2", ""] {
        let page = fixture
            .service
            .list(
                &logical("hosted"),
                &window(ItemOrder::Desc, None, 20, Some(filter)),
            )
            .await
            .expect("mismatch is an empty page");
        assert!(page.data.is_empty(), "{filter}");
        assert_eq!(page.first_id, None);
        assert!(!page.has_more);
    }
    assert_eq!(
        fixture.blobs.stat_calls.load(Ordering::SeqCst),
        stat_calls,
        "an environment mismatch never stats blobs"
    );

    // A legacy `none` row normalized to an empty environment id.
    let legacy = EnvironmentRef {
        kind: EnvironmentKind::None,
        id: Some("legacy-id".to_owned()),
    };
    fixture.session("legacy", legacy).await;
    let sha = seed_blob(&fixture, b"legacy");
    fixture
        .artifact(row("legacy", "art_l", "l.txt", &sha, 20))
        .await;
    let page = fixture
        .service
        .list(
            &logical("legacy"),
            &window(ItemOrder::Desc, None, 20, Some("")),
        )
        .await
        .expect("empty environment filter");
    assert_eq!(page.data.len(), 1);
    assert_eq!(page.data[0].environment_id, "");
    let page = fixture
        .service
        .list(
            &logical("legacy"),
            &window(ItemOrder::Desc, None, 20, Some("legacy-id")),
        )
        .await
        .expect("legacy id is not an environment id");
    assert!(page.data.is_empty());
}

#[tokio::test]
async fn missing_sessions_and_foreign_artifacts_are_distinct_not_found_errors() {
    let fixture = Fixture::new();
    let ghost = logical("ghost");
    let sha = seed_blob(&fixture, b"ghost");
    let missing_upload = upload("x.txt");
    let errors = vec![
        fixture
            .service
            .list(&ghost, &window(ItemOrder::Desc, None, 20, None))
            .await
            .expect_err("list missing session"),
        fixture
            .service
            .get(&ghost, "art_x")
            .await
            .expect_err("get missing session"),
        fixture
            .service
            .content_head(&ghost, "art_x")
            .await
            .expect_err("head missing session"),
        fixture
            .service
            .open_content(&ghost, "art_x", None)
            .await
            .err()
            .expect("open missing session"),
        fixture
            .service
            .delete(&ghost, "art_x")
            .await
            .expect_err("delete missing session"),
        run_upload(&fixture.service, "ghost", &missing_upload, b"x")
            .await
            .expect_err("upload missing session"),
    ];
    for error in errors {
        assert_error(&error, ErrorKind::NotFound, ErrorCode::UnknownAgent);
        assert_eq!(error.details()["logicalId"], json!("ghost"));
    }
    let _ = sha;

    fixture.session("agent-a", EnvironmentRef::none()).await;
    fixture.session("agent-b", EnvironmentRef::none()).await;
    let sha = seed_blob(&fixture, b"belongs to b");
    fixture
        .artifact(row("agent-b", "art_b", "b.txt", &sha, 50))
        .await;

    for error in [
        fixture
            .service
            .get(&logical("agent-a"), "art_b")
            .await
            .expect_err("foreign get"),
        fixture
            .service
            .content_head(&logical("agent-a"), "art_b")
            .await
            .expect_err("foreign head"),
        fixture
            .service
            .open_content(&logical("agent-a"), "art_b", None)
            .await
            .err()
            .expect("foreign open"),
        fixture
            .service
            .delete(&logical("agent-a"), "art_b")
            .await
            .expect_err("foreign delete"),
        fixture
            .service
            .get(&logical("agent-a"), "art_absent")
            .await
            .expect_err("absent get"),
    ] {
        assert_error(&error, ErrorKind::NotFound, ErrorCode::UnknownArtifact);
        assert!(error.details().is_null());
    }
    let page = fixture
        .service
        .list(
            &logical("agent-a"),
            &window(ItemOrder::Desc, None, 20, None),
        )
        .await
        .expect("a sees none of b");
    assert!(page.data.is_empty());
    // The artifact still belongs to agent-b.
    assert!(fixture
        .service
        .get(&logical("agent-b"), "art_b")
        .await
        .is_ok());
}

#[tokio::test]
async fn list_stats_are_bounded_by_read_concurrency_and_io_timeout() {
    let fixture = Fixture::with(2, 2_000, 1024 * 1024);
    fixture.session("agent-a", EnvironmentRef::none()).await;
    for index in 1..=5u8 {
        let content = vec![b'x'; usize::from(index)];
        let sha = seed_blob(&fixture, &content);
        fixture
            .artifact(row(
                "agent-a",
                &format!("art_{index}"),
                &format!("f{index}.txt"),
                &sha,
                i64::from(index),
            ))
            .await;
    }
    fixture.blobs.set_stat_delay(Duration::from_millis(25));
    let page = fixture
        .service
        .list(
            &logical("agent-a"),
            &window(ItemOrder::Desc, None, 10, None),
        )
        .await
        .expect("bounded list");
    let ids: Vec<&str> = page.data.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, vec!["art_5", "art_4", "art_3", "art_2", "art_1"]);
    let sizes: Vec<i64> = page.data.iter().map(|item| item.size_bytes).collect();
    assert_eq!(sizes, vec![5, 4, 3, 2, 1]);
    let peak = fixture.blobs.max_stats_in_flight.load(Ordering::SeqCst);
    assert!(
        peak <= 2,
        "read_concurrency must cap in-flight stats: {peak}"
    );
    assert_eq!(peak, 2, "stats should overlap up to the cap: {peak}");

    let timed = Fixture::with(2, 20, 1024 * 1024);
    timed.session("agent-t", EnvironmentRef::none()).await;
    let sha = seed_blob(&timed, b"late");
    timed
        .artifact(row("agent-t", "art_t", "t.txt", &sha, 10))
        .await;
    timed.blobs.set_stat_delay(Duration::from_millis(250));
    for error in [
        timed
            .service
            .list(
                &logical("agent-t"),
                &window(ItemOrder::Desc, None, 10, None),
            )
            .await
            .expect_err("list timeout"),
        timed
            .service
            .get(&logical("agent-t"), "art_t")
            .await
            .expect_err("get timeout"),
        timed
            .service
            .content_head(&logical("agent-t"), "art_t")
            .await
            .expect_err("head timeout"),
        run_upload(&timed.service, "agent-t", &upload("t.txt"), b"late upload")
            .await
            .expect_err("upload timeout"),
    ] {
        assert_storage_unavailable(&error);
    }
    assert_eq!(timed.staged_files(), 0);
}
