//! Contract checks against isolated real PostgreSQL schemas.

use super::*;
use crate::store::postgres::test_fixture::{session, TestSchema};
use crate::store::SwarmStore;

fn info(id: &str, created_at: i64) -> StoreInfo {
    StoreInfo {
        id: id.into(),
        name: Some("备忘".into()),
        metadata: Some(BTreeMap::from([("owner".into(), "demo".into())])),
        created_at,
    }
}

fn note(id: &str, path: &str) -> MemoryNote {
    MemoryNote {
        meta: NoteMetadata {
            id: id.into(),
            path: path.into(),
            revision: 1,
            created_at: 10,
            updated_at: 10,
        },
        content: "测试".into(),
    }
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn stores_page_by_time_and_id_and_patch_nullable_fields() {
    let fixture = TestSchema::create_required().await;
    let db = fixture.store().await;
    let catalog = db.swarm_catalog().expect("catalog");
    let kind = StoreKind::History;
    for (id, created_at) in [("histstore_c", 1), ("histstore_b", 2), ("histstore_a", 2)] {
        catalog
            .create_store(kind, info(id, created_at))
            .await
            .expect("history");
    }
    catalog
        .create_store(StoreKind::Memory, info("memstore_a", 3))
        .await
        .expect("memory");
    assert_eq!(
        catalog.list_stores(kind, None, 1).await.expect("two rows"),
        [info("histstore_b", 2), info("histstore_a", 2)]
    );
    let after = StoreCursor {
        at: 2,
        id: "histstore_b".into(),
    };
    assert_eq!(
        catalog
            .list_stores(kind, Some(&after), 2)
            .await
            .expect("second page"),
        [info("histstore_a", 2), info("histstore_c", 1)]
    );
    assert!(matches!(
        catalog.get_store(kind, "memstore_a").await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        catalog.delete_history_store("memstore_a").await,
        Err(StoreError::NotFound(_))
    ));

    let patch = StorePatch {
        name: UpdateField::Clear,
        metadata: UpdateField::Keep,
    };
    let updated = catalog
        .update_store(kind, "histstore_a", patch)
        .await
        .expect("clear name");
    assert_eq!(
        updated,
        StoreInfo {
            name: None,
            ..info("histstore_a", 2)
        }
    );
    let patch = StorePatch {
        name: UpdateField::Set("new".into()),
        metadata: UpdateField::Clear,
    };
    let updated = catalog
        .update_store(kind, "histstore_a", patch)
        .await
        .expect("clear metadata");
    assert_eq!(updated.name.as_deref(), Some("new"));
    assert_eq!(updated.metadata, None);
    assert_eq!(
        catalog
            .get_store(kind, "histstore_a")
            .await
            .expect("reread"),
        updated
    );
    db.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn enrollment_checks_root_generation_is_idempotent_and_cascades_both_ways() {
    let fixture = TestSchema::create_required().await;
    let db = fixture.store().await;
    let history = "histstore_h";
    db.create_store(StoreKind::History, info(history, 1))
        .await
        .expect("history");
    assert!(db
        .list_members(history, None, 1)
        .await
        .expect("empty")
        .is_empty());
    assert!(matches!(
        db.list_members("histstore_missing", None, 1).await,
        Err(StoreError::NotFound(_))
    ));
    for id in ["a", "b"] {
        let row = session(id, "/workspace");
        let root = row.root_session_id.clone();
        db.swarm_upsert_session(row).await.expect("session");
        db.enroll_session(history, id, &root, 3)
            .await
            .expect("first enrollment");
    }
    db.enroll_session(history, "a", "root-a", 4)
        .await
        .expect("idempotent");
    let page = db.list_members(history, None, 1).await.expect("members");
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].root_session_id, "root-b");
    assert_eq!(
        page[1].cursor,
        StoreCursor {
            at: 3,
            id: "a".into()
        }
    );
    assert_eq!(
        db.list_members(history, Some(&page[0].cursor), 1)
            .await
            .expect("next page"),
        page[1..]
    );
    db.swarm_delete_session("a")
        .await
        .expect("delete enrolled session");
    let mut replacement = session("a", "/workspace");
    replacement.root_session_id = "replacement".into();
    db.swarm_upsert_session(replacement)
        .await
        .expect("recreate");
    assert!(matches!(
        db.enroll_session(history, "a", "root-a", 5).await,
        Err(StoreError::NotFound(_))
    ));
    assert_eq!(
        db.list_members(history, None, 2).await.expect("only b"),
        page[..1]
    );
    db.delete_history_store(history)
        .await
        .expect("delete history");
    assert_eq!(fixture.count("swarm_history_sessions").await, 0);
    assert_eq!(fixture.count("swarm_sessions").await, 2);
    db.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn memory_notes_are_store_scoped_unique_by_path_and_revision_guarded() {
    let fixture = TestSchema::create_required().await;
    let db = fixture.store().await;
    let store = "memstore_a";
    let other = "memstore_b";
    for id in [store, other] {
        db.create_store(StoreKind::Memory, info(id, 1))
            .await
            .expect("memory");
    }
    let first = note("note_a", "/a");
    let second = note("note_b", "/b");
    assert_eq!(
        db.create_note(store, first.clone()).await.expect("first"),
        first
    );
    db.create_note(store, second.clone()).await.expect("second");
    assert!(matches!(
        db.create_note(store, note("note_c", "/a")).await,
        Err(StoreError::Conflict(_))
    ));
    db.create_note(other, note("note_c", "/a"))
        .await
        .expect("same path, separate store");
    assert_eq!(db.get_note_by_path(store, "/a").await.unwrap(), first);
    assert_eq!(
        db.get_note_by_path(other, "/a").await.unwrap().meta.id,
        "note_c"
    );
    assert!(matches!(
        db.get_note(other, "note_a").await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        db.update_note(other, "note_a", 1, "foreign", 11).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        db.delete_note(other, "note_a", 1).await,
        Err(StoreError::NotFound(_))
    ));
    assert_eq!(
        db.list_notes(store, None, 1).await.expect("metadata only"),
        [second.meta.clone(), first.meta.clone()]
    );
    assert_eq!(
        db.list_notes(store, Some("note_b"), 1)
            .await
            .expect("after b"),
        [first.meta]
    );
    assert!(db
        .list_notes(store, Some("note_a"), 1)
        .await
        .expect("end")
        .is_empty());
    assert!(matches!(
        db.list_notes("memstore_missing", None, 1).await,
        Err(StoreError::NotFound(_))
    ));
    let (left, right) = tokio::join!(
        db.update_note(store, "note_a", 1, "left", 11),
        db.update_note(store, "note_a", 1, "right", 11)
    );
    let winner = match (left, right) {
        (Ok(note), Err(StoreError::Conflict(_))) | (Err(StoreError::Conflict(_)), Ok(note)) => note,
        result => panic!("expected exactly one writer to win: {result:?}"),
    };
    assert_eq!(winner.meta.revision, 2);
    assert_eq!(winner.meta.updated_at, 11);
    assert_eq!(db.get_note(store, "note_a").await.expect("winner"), winner);
    assert!(matches!(
        db.delete_note(store, "note_a", 1).await,
        Err(StoreError::Conflict(_))
    ));
    db.delete_note(store, "note_a", 2)
        .await
        .expect("current deletion");
    assert!(matches!(
        db.get_note(store, "note_a").await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        db.get_note_by_path(store, "/a").await,
        Err(StoreError::NotFound(_))
    ));
    db.create_note(store, note("note_new", "/a")).await.unwrap();
    assert_eq!(
        db.get_note_by_path(store, "/a").await.unwrap().meta.id,
        "note_new"
    );
    db.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn wrong_store_kind_is_rejected_even_for_direct_sql_writes() {
    let fixture = TestSchema::create_required().await;
    let db = fixture.store().await;
    db.create_store(StoreKind::History, info("histstore_h", 1))
        .await
        .expect("history");
    db.create_store(StoreKind::Memory, info("memstore_m", 1))
        .await
        .expect("memory");
    db.swarm_upsert_session(session("a", "/workspace"))
        .await
        .expect("session");
    assert!(matches!(
        db.create_note("histstore_h", note("note_a", "/a")).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        db.enroll_session("memstore_m", "a", "root-a", 4).await,
        Err(StoreError::NotFound(_))
    ));
    for statement in [
        "INSERT INTO swarm_history_sessions VALUES ('memstore_m', 'a', 3)",
        "INSERT INTO swarm_memory_notes VALUES ('note_a', 'histstore_h', '/a', 'bad', 1, 3, 3)",
        "UPDATE swarm_stores SET kind = 'history' WHERE store_id = 'memstore_m'",
    ] {
        let error = sqlx::query(statement)
            .execute(db.pool())
            .await
            .expect_err("kind CHECK");
        assert_eq!(
            error
                .as_database_error()
                .and_then(|db| db.code())
                .as_deref(),
            Some("23514")
        );
    }
    db.close().await.expect("close");
    fixture.close().await;
}
