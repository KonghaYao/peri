//! v4 session agent snapshot migration (real PostgreSQL, `#[ignore]`d).
//!
//! Every case uses the strict fixture: without `PERI_TEST_POSTGRES_URL` an
//! explicit run fails instead of passing as a skip.
//!
//! Run with an isolated DSN:
//! `cargo test -p peri-swarm --lib -- --ignored store::postgres::schema::tests::v4`

use super::super::{
    create_v1_schema, swarm_v3_schema, swarm_v4_schema, vault_schema, PIN_VERSION_SQL,
    SWARM_STATE_CONTRACT, SWARM_STATE_ENGINE,
};
use super::migration::{insert_legacy_session, install_v1, install_v2, LEGACY_CREATED_AT};
use crate::store::postgres::test_fixture::{session, TestSchema};
use crate::store::{SwarmStateError, SwarmStateStore, SwarmStore};

async fn install_v3(fixture: &TestSchema) {
    let pool = fixture.pool().await;
    let mut tx = pool.begin().await.expect("v3 transaction");
    create_v1_schema(&mut tx).await.expect("v1 DDL");
    vault_schema::create(&mut tx).await.expect("Vault DDL");
    swarm_v3_schema::create(&mut tx).await.expect("v3 DDL");
    sqlx::query(PIN_VERSION_SQL)
        .bind(3)
        .bind(SWARM_STATE_ENGINE)
        .bind(SWARM_STATE_CONTRACT)
        .bind(LEGACY_CREATED_AT)
        .execute(&mut *tx)
        .await
        .expect("登记 v3");
    tx.commit().await.expect("提交 v3 fixture");
    pool.close().await;
}

async fn install_v4(fixture: &TestSchema) {
    let pool = fixture.pool().await;
    let mut tx = pool.begin().await.expect("v4 transaction");
    create_v1_schema(&mut tx).await.expect("v1 DDL");
    vault_schema::create(&mut tx).await.expect("Vault DDL");
    swarm_v3_schema::create(&mut tx).await.expect("v3 DDL");
    swarm_v4_schema::create(&mut tx).await.expect("v4 DDL");
    sqlx::query(PIN_VERSION_SQL)
        .bind(4)
        .bind(SWARM_STATE_ENGINE)
        .bind(SWARM_STATE_CONTRACT)
        .bind(LEGACY_CREATED_AT)
        .execute(&mut *tx)
        .await
        .expect("登记 v4");
    tx.commit().await.expect("提交 v4 fixture");
    pool.close().await;
}

/// The v5 verifier compares against these exact catalog collation names:
/// unqualified TEXT columns carry the server `default` collation
/// (attcollation = 100), only `artifact_id` is pinned to `C`, and jsonb/int8
/// columns have no collation at all.
async fn assert_v5_catalog_collations(fixture: &TestSchema) {
    let pool = fixture.pool().await;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT a.attname::text, COALESCE(c.collname, '') AS collation
         FROM pg_catalog.pg_attribute a
         JOIN pg_catalog.pg_class t ON t.oid = a.attrelid
         LEFT JOIN pg_catalog.pg_collation c ON c.oid = a.attcollation
         WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
           AND t.relname = 'swarm_artifacts'
           AND a.attnum > 0 AND NOT a.attisdropped
         ORDER BY a.attnum",
    )
    .fetch_all(&pool)
    .await
    .expect("v5 column collations");
    pool.close().await;
    let expected: Vec<(String, String)> = [
        ("artifact_id", "C"),
        ("logical_id", "default"),
        ("name", "default"),
        ("sha256", "default"),
        ("metadata_json", ""),
        ("source", "default"),
        ("created_at", ""),
        ("expires_at", ""),
        ("idempotency_key", "default"),
    ]
    .into_iter()
    .map(|(name, collation)| (name.to_owned(), collation.to_owned()))
    .collect();
    assert_eq!(rows, expected);
}

async fn column_exists(fixture: &TestSchema, column: &str) -> bool {
    let pool = fixture.pool().await;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM pg_catalog.pg_attribute a
            JOIN pg_catalog.pg_class t ON t.oid = a.attrelid
            WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
              AND t.relname = 'swarm_sessions' AND a.attname = $1
              AND a.attnum > 0 AND NOT a.attisdropped)",
    )
    .bind(column)
    .fetch_one(&pool)
    .await
    .expect("column probe");
    pool.close().await;
    exists
}

async fn index_exists(fixture: &TestSchema) -> bool {
    let pool = fixture.pool().await;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_class
          WHERE relnamespace = pg_catalog.current_schema()::regnamespace
            AND relname = 'swarm_sessions_by_agent_id')",
    )
    .fetch_one(&pool)
    .await
    .expect("index probe");
    pool.close().await;
    exists
}

async fn constraint_exists(fixture: &TestSchema, name: &str) -> bool {
    let pool = fixture.pool().await;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint
          WHERE connamespace = pg_catalog.current_schema()::regnamespace AND conname = $1)",
    )
    .bind(name)
    .fetch_one(&pool)
    .await
    .expect("constraint probe");
    pool.close().await;
    exists
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn fresh_open_installs_v5_and_verify_only_does_not_change_schema() {
    let fixture = TestSchema::create_required().await;
    let store = fixture.store().await;
    assert_eq!(
        fixture.meta().await,
        [(5, SWARM_STATE_ENGINE.into(), SWARM_STATE_CONTRACT.into())]
    );
    assert!(column_exists(&fixture, "agent_id").await);
    assert!(column_exists(&fixture, "agent_json").await);
    assert!(index_exists(&fixture).await);
    assert!(constraint_exists(&fixture, swarm_v4_schema::AGENT_ID_CHECK).await);
    assert!(constraint_exists(&fixture, swarm_v4_schema::AGENT_JSON_CHECK).await);
    assert_v5_catalog_collations(&fixture).await;
    store.close().await.expect("close current store");

    let before = fixture.relations().await;
    let current = SwarmStateStore::open_existing_current(&fixture.config())
        .await
        .expect("verify-only open of v5");
    current.close().await.expect("close verify-only store");
    assert_eq!(fixture.relations().await, before);
    assert_eq!(fixture.meta().await[0].0, 5);
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn v4_open_installs_v5_artifacts_with_default_text_collations() {
    let fixture = TestSchema::create_required().await;
    install_v4(&fixture).await;
    assert_eq!(fixture.meta().await[0].0, 4);
    let store = fixture.store().await;
    assert_eq!(
        fixture.meta().await,
        [(5, SWARM_STATE_ENGINE.into(), SWARM_STATE_CONTRACT.into())]
    );
    assert!(
        fixture
            .relations()
            .await
            .iter()
            .any(|(kind, name)| kind == "r" && name == "swarm_artifacts"),
        "v4 → v5 must install swarm_artifacts"
    );
    assert_v5_catalog_collations(&fixture).await;
    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn v1_v2_v3_backfill_root_with_mcp_and_preserve_existing_rows() {
    for version in [1, 2, 3] {
        let fixture = TestSchema::create_required().await;
        match version {
            1 => install_v1(&fixture).await,
            2 => install_v2(&fixture).await,
            _ => install_v3(&fixture).await,
        }
        let expected = session("legacy", "/workspace");
        let mut null_model = session("legacy-null-model", "/workspace-null");
        null_model.model = None;
        null_model.instructions = Some(String::new());
        let pool = fixture.pool().await;
        insert_legacy_session(&pool, &expected).await;
        insert_legacy_session(&pool, &null_model).await;
        pool.close().await;

        let store = SwarmStateStore::open(&fixture.config())
            .await
            .expect("migrate to v5");
        let row = store
            .swarm_get_session("legacy")
            .await
            .expect("read")
            .expect("row");
        assert_eq!(row.agent_id, "root", "v{version} root backfill");
        assert_eq!(
            row.agent,
            crate::domain::SessionAgentAttributes::default(),
            "v{version} default attributes"
        );
        assert_eq!(row.model.as_deref(), Some("stub-model"));
        assert_eq!(row.instructions.as_deref(), Some("be concise"));
        assert_eq!(row.mcp_tools, expected.mcp_tools, "mcp bytes survive");
        assert_eq!(row.created_at, expected.created_at);
        let null_row = store
            .swarm_get_session("legacy-null-model")
            .await
            .expect("read")
            .expect("row");
        assert_eq!(null_row.model, None);
        assert_eq!(null_row.instructions.as_deref(), Some(""));
        assert_eq!(
            null_row.agent_resource().model,
            "",
            "a NULL model projects the official empty string"
        );
        assert_eq!(
            store
                .swarm_list_sessions(&crate::domain::SessionsWindow {
                    order: crate::domain::ItemOrder::Asc,
                    after: None,
                    limit: 10,
                    agent_id: Some("root".to_owned()),
                    metadata: Default::default(),
                })
                .await
                .expect("list")
                .len(),
            2,
            "backfilled rows are visible"
        );
        store.close().await.expect("close");
        assert_eq!(fixture.meta().await[0].0, 5);
        assert_v5_catalog_collations(&fixture).await;
        let pool = fixture.pool().await;
        let created: String = sqlx::query_scalar("SELECT created_at FROM swarm_meta")
            .fetch_one(&pool)
            .await
            .expect("meta created_at");
        assert_eq!(created, LEGACY_CREATED_AT);
        let service_tier: String =
            sqlx::query_scalar("SELECT agent_json->>'service_tier' FROM swarm_sessions")
                .fetch_one(&pool)
                .await
                .expect("agent_json");
        assert_eq!(service_tier, "auto");
        pool.close().await;
        fixture.close().await;
    }
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn concurrent_v3_opens_backfill_and_advance_once() {
    let fixture = TestSchema::create_with_options_required(Some(
        "-c default_transaction_isolation=repeatable\\ read",
    ))
    .await;
    install_v3(&fixture).await;
    let expected = session("legacy", "/workspace");
    let pool = fixture.pool().await;
    insert_legacy_session(&pool, &expected).await;
    sqlx::raw_sql(
        "CREATE TABLE v4_update_count(n BIGINT);
         CREATE FUNCTION record_v4_update() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN INSERT INTO v4_update_count VALUES (NEW.version); RETURN NEW; END $$;
         CREATE TRIGGER count_v4_update AFTER UPDATE ON swarm_meta
            FOR EACH ROW EXECUTE FUNCTION record_v4_update()",
    )
    .execute(&pool)
    .await
    .expect("migration counter");
    pool.close().await;

    let config = fixture.config();
    let (a, b) = tokio::join!(
        SwarmStateStore::open(&config),
        SwarmStateStore::open(&config)
    );
    let a = a.expect("replica A");
    let b = b.expect("replica B");
    let row = b
        .swarm_get_session("legacy")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.agent_id, "root");
    assert_eq!(row.agent, crate::domain::SessionAgentAttributes::default());
    let pool = fixture.pool().await;
    let updates: Vec<i64> = sqlx::query_scalar("SELECT n FROM v4_update_count")
        .fetch_all(&pool)
        .await
        .expect("update count");
    assert_eq!(updates, [5], "3→5 advances the identity row once");
    let nulls: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM swarm_sessions WHERE agent_id IS NULL OR agent_json IS NULL",
    )
    .fetch_one(&pool)
    .await
    .expect("backfill completeness");
    assert_eq!(nulls, 0);
    assert_eq!(
        fixture.meta().await,
        [(5, SWARM_STATE_ENGINE.into(), SWARM_STATE_CONTRACT.into())]
    );
    a.close().await.expect("close A");
    b.close().await.expect("close B");
    pool.close().await;
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn version_write_failure_rolls_back_v4_columns_data_and_index() {
    let fixture = TestSchema::create_required().await;
    install_v3(&fixture).await;
    let expected = session("legacy", "/workspace");
    let pool = fixture.pool().await;
    insert_legacy_session(&pool, &expected).await;
    sqlx::query("ALTER TABLE swarm_meta ADD CHECK (version = 3)")
        .execute(&pool)
        .await
        .expect("version guard");
    let before = fixture.relations().await;
    pool.close().await;

    let error = SwarmStateStore::open(&fixture.config())
        .await
        .expect_err("version write must fail");
    assert!(
        matches!(error, SwarmStateError::Schema(ref detail) if detail.contains("advance schema version")),
        "{error:?}"
    );
    assert_eq!(fixture.relations().await, before, "v4 DDL must roll back");
    assert!(!column_exists(&fixture, "agent_id").await);
    assert!(!column_exists(&fixture, "agent_json").await);
    assert!(!index_exists(&fixture).await);
    assert!(!constraint_exists(&fixture, swarm_v4_schema::AGENT_ID_CHECK).await);
    assert_eq!(fixture.meta().await[0].0, 3);

    let pool = fixture.pool().await;
    sqlx::query("ALTER TABLE swarm_meta DROP CONSTRAINT swarm_meta_version_check")
        .execute(&pool)
        .await
        .expect("drop version guard");
    pool.close().await;
    let store = SwarmStateStore::open(&fixture.config())
        .await
        .expect("retry after removing the injection");
    let row = store
        .swarm_get_session("legacy")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row.agent_id, "root");
    store.close().await.expect("close");
    fixture.close().await;
}

async fn fresh_v4_fixture() -> TestSchema {
    let fixture = TestSchema::create_required().await;
    fixture.store().await.close().await.expect("install v4");
    fixture
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn reserved_or_drifted_v4_objects_fail_closed() {
    // A missing derived index is repaired by a normal open.
    let fixture = fresh_v4_fixture().await;
    fixture
        .execute("DROP INDEX swarm_sessions_by_agent_id")
        .await;
    fixture.store().await.close().await.expect("repair index");
    assert!(index_exists(&fixture).await);
    fixture.close().await;

    for (break_shape, expected) in [
        (
            "ALTER TABLE swarm_sessions ALTER COLUMN agent_id DROP NOT NULL",
            "swarm_sessions.agent_id",
        ),
        (
            "ALTER TABLE swarm_sessions DROP CONSTRAINT swarm_sessions_agent_json_v4_check",
            "missing or invalid v4 constraint",
        ),
        (
            "DROP INDEX swarm_sessions_by_agent_id; \
             CREATE INDEX swarm_sessions_by_agent_id ON swarm_sessions (logical_id, agent_id)",
            "missing or invalid index: swarm_sessions_by_agent_id",
        ),
    ] {
        let fixture = fresh_v4_fixture().await;
        fixture.execute(break_shape).await;
        let error = SwarmStateStore::open(&fixture.config())
            .await
            .expect_err("drifted v4 shape must fail closed");
        assert!(
            matches!(error, SwarmStateError::Schema(ref detail) if detail.contains(expected)),
            "{error:?} (expected {expected})"
        );
        assert_eq!(fixture.meta().await[0].0, 5);
        fixture.close().await;
    }

    for (add, expected) in [
        (
            "ALTER TABLE swarm_sessions ADD COLUMN agent_id TEXT",
            "reserved v4 session agent object",
        ),
        (
            "CREATE INDEX swarm_sessions_by_agent_id ON swarm_sessions (logical_id)",
            "reserved v4 session agent object",
        ),
        (
            "ALTER TABLE swarm_sessions ADD CONSTRAINT swarm_sessions_agent_id_v4_check CHECK (true)",
            "reserved v4 session agent object",
        ),
    ] {
        let fixture = TestSchema::create_required().await;
        install_v3(&fixture).await;
        let error = {
            // The migration itself must refuse the pre-existing object.
            fixture.execute(add).await;
            SwarmStateStore::open(&fixture.config())
                .await
                .expect_err("pre-existing v4 object must be refused")
        };
        assert!(
            matches!(error, SwarmStateError::Schema(ref detail) if detail.contains(expected)),
            "{error:?} (expected {expected})"
        );
        assert_eq!(fixture.meta().await[0].0, 3);
        fixture.close().await;
    }
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn v4_snapshot_round_trips_typed_attributes_and_rejects_bad_json() {
    let fixture = fresh_v4_fixture().await;
    let store = fixture.store().await;
    let mut expected = session("saved", "/workspace");
    expected.agent_id = "agent_saved".to_owned();
    expected.agent.name = Some("Saved".to_owned());
    expected.agent.service_tier = crate::domain::ServiceTier::Flex;
    store
        .swarm_upsert_session(expected.clone())
        .await
        .expect("snapshot insert");
    let row = store
        .swarm_get_session("saved")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(row, expected);
    let resource = row.agent_resource();
    assert_eq!(resource.id, "agent_saved");
    assert_eq!(resource.name.as_deref(), Some("Saved"));
    assert_eq!(resource.service_tier, crate::domain::ServiceTier::Flex);
    store.close().await.expect("close");

    let pool = fixture.pool().await;
    sqlx::query(
        "UPDATE swarm_sessions SET agent_json = jsonb_build_object(
            'name', NULL,
            'reasoning', '{}'::jsonb,
            'text', '{}'::jsonb,
            'service_tier', 'not-a-tier',
            'multi_agent', '{}'::jsonb,
            'compaction', '{}'::jsonb,
            'experimental', '{}'::jsonb)",
    )
    .execute(&pool)
    .await
    .expect("corrupt a typed attribute");
    pool.close().await;
    let store = fixture.store().await;
    let read = store.swarm_get_session("saved").await;
    assert!(read.is_err(), "an unknown enum value must fail closed");
    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn v5_rejects_weakened_artifact_name_check() {
    let fixture = TestSchema::create_required().await;
    fixture.store().await.close().await.expect("close v5");
    fixture
        .execute(
            "ALTER TABLE swarm_artifacts DROP CONSTRAINT swarm_artifacts_name_check, \
         ADD CONSTRAINT swarm_artifacts_name_check CHECK \
         (octet_length(name) >= 1 OR octet_length(name) <= 255)",
        )
        .await;
    let error = SwarmStateStore::open_existing_current(&fixture.config())
        .await
        .expect_err("weakened CHECK must fail verification");
    assert!(
        error.to_string().contains("swarm_artifacts_name_check"),
        "{error}"
    );
    fixture.close().await;
}
