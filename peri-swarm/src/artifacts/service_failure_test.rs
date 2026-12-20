//! Failure mapping tests: store and blob errors become `storage_unavailable`.

use std::sync::atomic::Ordering;

use serde_json::Map;

use super::test_fixture::*;
use crate::artifacts::blob::BlobRange;
use crate::artifacts::ArtifactUpload;
use crate::domain::{EnvironmentRef, ErrorCode, ErrorKind, ItemOrder};

#[tokio::test]
async fn blob_and_store_failures_map_to_storage_unavailable() {
    let fixture = Fixture::new();
    fixture.session("agent-a", EnvironmentRef::none()).await;
    let good_sha = seed_blob(&fixture, b"good");
    let missing_sha = sha_hex(b"missing blob");
    fixture
        .artifact(row("agent-a", "art_good", "good.txt", &good_sha, 10))
        .await;
    fixture
        .artifact(row(
            "agent-a",
            "art_missing",
            "missing.txt",
            &missing_sha,
            20,
        ))
        .await;
    fixture
        .artifact(row(
            "agent-a",
            "art_corrupt",
            "corrupt.txt",
            "not-a-digest",
            30,
        ))
        .await;

    for error in [
        fixture
            .service
            .get(&logical("agent-a"), "art_missing")
            .await
            .expect_err("missing blob get"),
        fixture
            .service
            .content_head(&logical("agent-a"), "art_missing")
            .await
            .expect_err("missing blob head"),
        fixture
            .service
            .open_content(&logical("agent-a"), "art_missing", None)
            .await
            .err()
            .expect("missing blob open"),
        fixture
            .service
            .get(&logical("agent-a"), "art_corrupt")
            .await
            .expect_err("invalid digest get"),
        fixture
            .service
            .content_head(&logical("agent-a"), "art_corrupt")
            .await
            .expect_err("invalid digest head"),
        fixture
            .service
            .open_content(&logical("agent-a"), "art_corrupt", None)
            .await
            .err()
            .expect("invalid digest open"),
    ] {
        assert_storage_unavailable(&error);
    }

    fixture
        .service
        .delete(&logical("agent-a"), "art_corrupt")
        .await
        .expect("remove corrupt row");
    // Any failing stat fails the whole page, including the valid row.
    let error = fixture
        .service
        .list(
            &logical("agent-a"),
            &window(ItemOrder::Desc, None, 20, None),
        )
        .await
        .expect_err("list with missing blob");
    assert_storage_unavailable(&error);

    seed_blob(&fixture, b"missing blob");
    fixture
        .service
        .list(
            &logical("agent-a"),
            &window(ItemOrder::Desc, None, 20, None),
        )
        .await
        .expect("healthy page before isolated stat outage");
    // An unavailable blob store is also a 503, never a partial page.
    fixture.blobs.stat_unavailable.store(true, Ordering::SeqCst);
    let error = fixture
        .service
        .list(
            &logical("agent-a"),
            &window(ItemOrder::Desc, None, 20, None),
        )
        .await
        .expect_err("stat unavailable");
    assert_storage_unavailable(&error);
    fixture
        .blobs
        .stat_unavailable
        .store(false, Ordering::SeqCst);

    fixture.blobs.open_unavailable.store(true, Ordering::SeqCst);
    let error = fixture
        .service
        .open_content(&logical("agent-a"), "art_good", None)
        .await
        .err()
        .expect("open unavailable");
    assert_storage_unavailable(&error);
    fixture
        .blobs
        .open_unavailable
        .store(false, Ordering::SeqCst);

    // The blob port maps an unsatisfiable range to the 416 error kind.
    let error = fixture
        .service
        .open_content(
            &logical("agent-a"),
            "art_good",
            Some(BlobRange {
                offset: 50,
                length: 1,
            }),
        )
        .await
        .err()
        .expect("range past end");
    assert_error(
        &error,
        ErrorKind::RangeNotSatisfiable,
        ErrorCode::InvalidRange,
    );

    fixture
        .blobs
        .write_unavailable
        .store(true, Ordering::SeqCst);
    let error = run_upload(&fixture.service, "agent-a", &upload("new.txt"), b"new body")
        .await
        .expect_err("write unavailable");
    assert_storage_unavailable(&error);
    assert_eq!(fixture.staged_files(), 0);
    fixture
        .blobs
        .write_unavailable
        .store(false, Ordering::SeqCst);

    fixture.store.detach_artifacts_port();
    for error in [
        fixture
            .service
            .list(
                &logical("agent-a"),
                &window(ItemOrder::Desc, None, 20, None),
            )
            .await
            .expect_err("detached port list"),
        fixture
            .service
            .get(&logical("agent-a"), "art_good")
            .await
            .expect_err("detached port get"),
        fixture
            .service
            .delete(&logical("agent-a"), "art_good")
            .await
            .expect_err("detached port delete"),
    ] {
        assert_storage_unavailable(&error);
    }
    let upload_with_key = ArtifactUpload::new(
        "keyed.txt".to_owned(),
        None,
        Map::new(),
        Some("idem-1".to_owned()),
    );
    let error = run_upload(&fixture.service, "agent-a", &upload_with_key, b"body")
        .await
        .expect_err("detached port upload");
    assert_storage_unavailable(&error);
}

#[tokio::test]
async fn store_read_failures_map_to_storage_unavailable() {
    let fixture = Fixture::new();
    fixture.session("agent-a", EnvironmentRef::none()).await;
    let sha = seed_blob(&fixture, b"body");
    fixture
        .artifact(row("agent-a", "art_1", "a.txt", &sha, 10))
        .await;
    fixture.store.fail_session_reads_after(0);
    for error in [
        fixture
            .service
            .list(
                &logical("agent-a"),
                &window(ItemOrder::Desc, None, 20, None),
            )
            .await
            .expect_err("list store failure"),
        fixture
            .service
            .get(&logical("agent-a"), "art_1")
            .await
            .expect_err("get store failure"),
        fixture
            .service
            .content_head(&logical("agent-a"), "art_1")
            .await
            .expect_err("head store failure"),
        fixture
            .service
            .open_content(&logical("agent-a"), "art_1", None)
            .await
            .err()
            .expect("open store failure"),
        fixture
            .service
            .delete(&logical("agent-a"), "art_1")
            .await
            .expect_err("delete store failure"),
        run_upload(&fixture.service, "agent-a", &upload("a.txt"), b"body")
            .await
            .expect_err("upload store failure"),
    ] {
        assert_storage_unavailable(&error);
    }
}

#[test]
fn storage_source_is_retained_outside_the_public_error() {
    use std::error::Error;
    let error = super::store_error(
        "create_artifact",
        crate::store::StoreError::Unavailable("backend down".into()),
    );
    assert_storage_unavailable(&error);
    assert!(error.source().unwrap().to_string().contains("backend down"));
    assert!(format!("{error:?}").contains("backend down"));
}
