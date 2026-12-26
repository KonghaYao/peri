//! Migration of an existing v5 installation and fail-closed catalog checks.

use super::super::{
    create_v1_schema, swarm_v3_schema, swarm_v4_schema, swarm_v5_schema, vault_schema,
    verify_after_commit_error, PIN_VERSION_SQL, SWARM_STATE_CONTRACT, SWARM_STATE_ENGINE,
};
use super::migration::LEGACY_CREATED_AT;
use crate::store::postgres::test_fixture::{session, TestSchema};
use crate::store::postgres::{codec::bind_session, sql::INSERT_SESSION_SQL};
use crate::store::{SwarmStateError, SwarmStateStore, SwarmStore};

async fn install_v5(fixture: &TestSchema) {
    let pool = fixture.pool().await;
    let mut tx = pool.begin().await.expect("v5 transaction");
    create_v1_schema(&mut tx).await.expect("v1 DDL");
    vault_schema::create(&mut tx).await.expect("Vault DDL");
    swarm_v3_schema::create(&mut tx).await.expect("v3 DDL");
    swarm_v4_schema::create(&mut tx).await.expect("v4 DDL");
    swarm_v5_schema::create(&mut tx).await.expect("v5 DDL");
    sqlx::query(PIN_VERSION_SQL)
        .bind(5_i64)
        .bind(SWARM_STATE_ENGINE)
        .bind(SWARM_STATE_CONTRACT)
        .bind(LEGACY_CREATED_AT)
        .execute(&mut *tx)
        .await
        .expect("pin v5");
    tx.commit().await.expect("commit v5");
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn concurrent_v5_opens_preserve_existing_data_and_advance_once() {
    let fixture = TestSchema::create_required().await;
    install_v5(&fixture).await;
    let config = fixture.config();
    let pool = fixture.pool().await;
    let legacy = session("legacy", "/workspace");
    // v5 already includes both mandatory v4 snapshot columns.
    bind_session(sqlx::query(INSERT_SESSION_SQL), &legacy)
        .expect("encode v5 session")
        .execute(&pool)
        .await
        .expect("insert v5 session");
    fixture
        .execute(
            "CREATE TABLE v6_updates(version BIGINT);
         CREATE FUNCTION log_v6_update() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN INSERT INTO v6_updates VALUES (NEW.version); RETURN NEW; END $$;
         CREATE TRIGGER v6_update AFTER UPDATE ON swarm_meta
             FOR EACH ROW EXECUTE FUNCTION log_v6_update()",
        )
        .await;
    let mut tx = pool.begin().await.expect("inspect v5");
    let error = verify_after_commit_error(&mut tx)
        .await
        .expect_err("still v5");
    assert!(error.to_string().contains("intact v5"));
    tx.rollback().await.expect("rollback inspection");
    assert!(matches!(
        SwarmStateStore::open_existing_current(&config).await,
        Err(SwarmStateError::SchemaVersion {
            found: 5,
            expected: 6
        })
    ));
    let (left, right) = tokio::join!(
        SwarmStateStore::open(&config),
        SwarmStateStore::open(&config)
    );
    let left = left.expect("first replica");
    let right = right.expect("second replica");
    let updates: Vec<i64> = sqlx::query_scalar("SELECT version FROM v6_updates")
        .fetch_all(&pool)
        .await
        .expect("identity updates");
    assert_eq!(updates, [6]);
    let created_at: String = sqlx::query_scalar("SELECT created_at FROM swarm_meta")
        .fetch_one(&pool)
        .await
        .expect("original identity");
    assert_eq!(created_at, LEGACY_CREATED_AT);
    assert_eq!(
        right
            .swarm_get_session("legacy")
            .await
            .expect("old session"),
        Some(legacy)
    );
    for table in [
        "swarm_stores",
        "swarm_history_sessions",
        "swarm_memory_notes",
    ] {
        assert_eq!(fixture.count(table).await, 0, "no implicit data in {table}");
    }
    left.close().await.expect("close first replica");
    right.close().await.expect("close second replica");
    pool.close().await;
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn reserved_objects_and_failed_version_write_leave_v5_intact() {
    let fixture = TestSchema::create_required().await;
    install_v5(&fixture).await;
    for (setup, expected, restore) in [
        (
            "CREATE TABLE swarm_memory_notes (opaque TEXT)",
            "reserved v6",
            "DROP TABLE swarm_memory_notes",
        ),
        (
            "CREATE INDEX swarm_history_by_session ON swarm_sessions (logical_id)",
            "reserved v6",
            "DROP INDEX swarm_history_by_session",
        ),
        (
            "ALTER TABLE swarm_meta ADD CHECK (version = 5)",
            "advance schema version",
            "SELECT 1",
        ),
    ] {
        fixture.execute(setup).await;
        let before = fixture.relations().await;
        let error = SwarmStateStore::open(&fixture.config())
            .await
            .expect_err("migration rejected");
        assert!(error.to_string().contains(expected), "{error:?}");
        assert_eq!(fixture.relations().await, before);
        assert_eq!(fixture.meta().await[0].0, 5);
        fixture.execute(restore).await;
    }
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn v6_repairs_only_missing_derived_indexes() {
    let fixture = TestSchema::create_required().await;
    fixture.store().await.close().await.expect("close");
    let before = fixture.relations().await;
    fixture.execute("DROP INDEX swarm_notes_by_store").await;
    SwarmStateStore::open_existing_current(&fixture.config())
        .await
        .expect_err("no DDL on verify-only open");
    fixture.store().await.close().await.expect("repair");
    assert_eq!(fixture.relations().await, before);
    for (change, expected, restore) in [
        (
            "DROP INDEX swarm_notes_by_store; CREATE INDEX swarm_notes_by_store ON swarm_memory_notes (note_id)",
            "invalid index: swarm_notes_by_store",
            "DROP INDEX swarm_notes_by_store",
        ),
        (
            "ALTER TABLE swarm_memory_notes ALTER COLUMN revision DROP NOT NULL",
            "swarm_memory_notes.revision",
            "ALTER TABLE swarm_memory_notes ALTER COLUMN revision SET NOT NULL",
        ),
        (
            "ALTER TABLE swarm_history_sessions DROP CONSTRAINT swarm_history_sessions_logical_id_fkey,
             ADD FOREIGN KEY (logical_id) REFERENCES swarm_sessions(logical_id)",
            "swarm_history_sessions_logical_id_fkey",
            "ALTER TABLE swarm_history_sessions DROP CONSTRAINT swarm_history_sessions_logical_id_fkey,
             ADD FOREIGN KEY (logical_id) REFERENCES swarm_sessions(logical_id) ON DELETE CASCADE",
        ),
        (
            "ALTER TABLE swarm_memory_notes DROP CONSTRAINT swarm_memory_notes_store_id_check,
             ADD CONSTRAINT swarm_memory_notes_store_id_check CHECK (true)",
            "swarm_memory_notes_store_id_check",
            "ALTER TABLE swarm_memory_notes DROP CONSTRAINT swarm_memory_notes_store_id_check,
             ADD CONSTRAINT swarm_memory_notes_store_id_check CHECK (starts_with(store_id, 'memstore_'))",
        ),
        ("DROP TABLE swarm_memory_notes", "swarm_memory_notes (table)", "SELECT 1"),
    ] {
        fixture.execute(change).await;
        let before = fixture.relations().await;
        let error = SwarmStateStore::open(&fixture.config()).await.expect_err("schema drift");
        assert!(error.to_string().contains(expected), "{error:?}");
        assert_eq!(fixture.relations().await, before);
        fixture.execute(restore).await;
    }
    fixture.close().await;
}
