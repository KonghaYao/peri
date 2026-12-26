//! Schema 版本决策及独立 PostgreSQL schema 上的迁移回归。

use std::collections::{BTreeMap, BTreeSet};

use super::{
    adopt_refusal, expected_columns, missing_columns, missing_tables, require_supported_meta,
    swarm_v3_schema, swarm_v4_schema, swarm_v5_schema, swarm_v6_schema, vault_schema, MetaRow,
    SchemaEpoch, CREATE_INDEX_SQL, CREATE_META_TABLE_SQL, CREATE_TABLE_SQL, SWARM_STATE_CONTRACT,
    SWARM_STATE_ENGINE, SWARM_STATE_SCHEMA_VERSION,
};
use crate::store::SwarmStateError;

#[path = "schema_test_v4.rs"]
mod v4;
#[path = "schema_test_v6.rs"]
mod v6;

fn meta(version: i64, engine: &str, contract: &str) -> MetaRow {
    MetaRow {
        version,
        engine: engine.to_owned(),
        contract: contract.to_owned(),
    }
}

fn current() -> MetaRow {
    meta(
        SWARM_STATE_SCHEMA_VERSION,
        SWARM_STATE_ENGINE,
        SWARM_STATE_CONTRACT,
    )
}

#[test]
fn the_owned_identity_is_version_six_on_postgres() {
    assert_eq!(SWARM_STATE_SCHEMA_VERSION, 6);
    assert_eq!(SWARM_STATE_ENGINE, "postgres");
    assert_eq!(SWARM_STATE_CONTRACT, "peri.swarm.postgres/v1");
    require_supported_meta(&current()).expect("this build's identity is supported");
    for legacy in [1, 2, 3, 4, 5] {
        require_supported_meta(&meta(legacy, SWARM_STATE_ENGINE, SWARM_STATE_CONTRACT))
            .expect("已登记的旧版本可迁移");
    }
}

#[test]
fn a_newer_version_fails_closed_with_a_repair_hint() {
    let error = require_supported_meta(&meta(7, SWARM_STATE_ENGINE, SWARM_STATE_CONTRACT))
        .expect_err("version 7 is not this build's");
    assert!(
        matches!(
            error,
            SwarmStateError::SchemaVersion {
                found: 7,
                expected: 6
            }
        ),
        "{error:?}"
    );
    let message = error.to_string();
    for hint in [
        "version 7",
        "expected 6",
        "PERI_SWARM_STATE_STORE",
        "README",
    ] {
        assert!(message.contains(hint), "missing {hint}: {message}");
    }
}

#[test]
fn an_older_version_fails_closed_too() {
    let error = require_supported_meta(&meta(0, SWARM_STATE_ENGINE, SWARM_STATE_CONTRACT))
        .expect_err("version 0 is not this build's");
    assert!(
        matches!(
            error,
            SwarmStateError::SchemaVersion {
                found: 0,
                expected: 6
            }
        ),
        "{error:?}"
    );
}

#[test]
fn a_foreign_engine_or_contract_is_a_schema_error() {
    let engine =
        require_supported_meta(&meta(1, "loom", SWARM_STATE_CONTRACT)).expect_err("foreign engine");
    assert!(
        matches!(&engine, SwarmStateError::Schema(detail) if detail.contains("engine=\"loom\"")),
        "{engine:?}"
    );
    let contract = require_supported_meta(&meta(1, SWARM_STATE_ENGINE, "peri.swarm.sqlite/v1"))
        .expect_err("foreign contract");
    assert!(
        matches!(&contract, SwarmStateError::Schema(detail) if detail.contains("peri.swarm.sqlite/v1")),
        "{contract:?}"
    );
}

#[test]
fn a_non_empty_schema_without_meta_is_refused() {
    let error = adopt_refusal(&["foreign_table".to_owned(), "other".to_owned()]);
    let message = error.to_string();
    assert!(message.contains("not empty"), "{message}");
    assert!(message.contains("foreign_table, other"), "{message}");
    assert!(message.contains("swarm_meta"), "{message}");
    assert!(message.contains("PERI_SWARM_STATE_STORE"), "{message}");
}

#[test]
fn the_peri_session_schema_gets_its_own_refusal() {
    let error = adopt_refusal(&["peri_store_meta".to_owned(), "threads".to_owned()]);
    let message = error.to_string();
    assert!(message.contains("Peri session store"), "{message}");
    assert!(message.contains("different database"), "{message}");
    assert!(!message.contains("not empty"), "{message}");
}

#[test]
fn a_long_relation_list_is_truncated() {
    let relations: Vec<String> = (0..12).map(|index| format!("table_{index}")).collect();
    let message = adopt_refusal(&relations).to_string();
    assert!(message.contains("table_7"), "{message}");
    assert!(!message.contains("table_8"), "{message}");
    assert!(message.contains('…'), "{message}");
}

#[test]
fn the_shape_check_reports_every_missing_column() {
    let mut actual: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (table, columns) in expected_columns(SchemaEpoch::V6) {
        actual
            .entry(table.to_owned())
            .or_default()
            .extend(columns.iter().map(|column| (*column).to_owned()));
    }
    for epoch in [
        SchemaEpoch::V1,
        SchemaEpoch::V2,
        SchemaEpoch::V3,
        SchemaEpoch::V4,
        SchemaEpoch::V5,
        SchemaEpoch::V6,
    ] {
        assert!(missing_columns(&actual, epoch).is_empty());
    }

    actual
        .get_mut("swarm_items")
        .expect("items")
        .remove("truncated");
    actual.remove("swarm_turns");
    let expected = vec![
        "swarm_items.truncated".to_owned(),
        "swarm_turns.logical_id".to_owned(),
        "swarm_turns.turn_id".to_owned(),
        "swarm_turns.status".to_owned(),
        "swarm_turns.created_at".to_owned(),
        "swarm_turns.started_at".to_owned(),
        "swarm_turns.completed_at".to_owned(),
        "swarm_turns.error_json".to_owned(),
        "swarm_turns.usage_json".to_owned(),
        "swarm_turns.subagent_id".to_owned(),
    ];
    assert_eq!(missing_columns(&actual, SchemaEpoch::V1), expected);
    assert_eq!(missing_columns(&actual, SchemaEpoch::V4), expected);
    assert_eq!(missing_columns(&actual, SchemaEpoch::V5), expected);
    assert_eq!(missing_columns(&actual, SchemaEpoch::V6), expected);
}

#[test]
fn the_expected_shape_covers_all_epochs() {
    assert_eq!(expected_columns(SchemaEpoch::V1).count(), 6);
    assert_eq!(expected_columns(SchemaEpoch::V2).count(), 9);
    assert_eq!(expected_columns(SchemaEpoch::V3).count(), 13);
    assert_eq!(expected_columns(SchemaEpoch::V4).count(), 14);
    assert_eq!(expected_columns(SchemaEpoch::V5).count(), 15);
    assert_eq!(expected_columns(SchemaEpoch::V6).count(), 18);
    assert_eq!(CREATE_TABLE_SQL.len(), 5);
    assert_eq!(CREATE_INDEX_SQL.len(), 2);
    assert_eq!(vault_schema::DDL.matches("CREATE TABLE ").count(), 3);
    assert_eq!(vault_schema::DDL.matches("CREATE INDEX ").count(), 1);
    assert_eq!(swarm_v3_schema::DDL.matches("CREATE TABLE ").count(), 4);
    assert_eq!(swarm_v3_schema::DDL.matches("CREATE INDEX ").count(), 4);
    assert_eq!(
        swarm_v3_schema::DDL.matches("CREATE UNIQUE INDEX ").count(),
        1
    );
    assert_eq!(swarm_v3_schema::INDEXES.len(), 5);
    assert_eq!(swarm_v4_schema::DDL.matches("ALTER TABLE ").count(), 2);
    assert_eq!(swarm_v4_schema::DDL.matches("CREATE INDEX ").count(), 1);
    assert_eq!(swarm_v5_schema::DDL.matches("CREATE TABLE ").count(), 1);
    assert_eq!(swarm_v5_schema::DDL.matches("CREATE INDEX ").count(), 2);
    assert_eq!(
        swarm_v5_schema::DDL.matches("CREATE UNIQUE INDEX ").count(),
        1
    );
    assert_eq!(swarm_v5_schema::INDEXES.len(), 3);
    assert_eq!(swarm_v6_schema::DDL.matches("CREATE TABLE ").count(), 3);
    assert_eq!(swarm_v6_schema::DDL.matches("CREATE INDEX ").count(), 4);
    assert_eq!(swarm_v6_schema::INDEXES.len(), 4);
    assert_eq!(
        CREATE_INDEX_SQL.len()
            + 1
            + swarm_v3_schema::INDEXES.len()
            + 1
            + swarm_v5_schema::INDEXES.len()
            + swarm_v6_schema::INDEXES.len(),
        16,
        "the v6 build owns sixteen explicit indexes"
    );
    assert_eq!(swarm_v5_schema::EXPECTED_COLUMNS.len(), 1);
    assert_eq!(swarm_v5_schema::EXPECTED_COLUMNS[0].0, "swarm_artifacts");
    assert_eq!(
        swarm_v5_schema::EXPECTED_COLUMNS[0].1,
        [
            "artifact_id",
            "logical_id",
            "name",
            "sha256",
            "metadata_json",
            "source",
            "created_at",
            "expires_at",
            "idempotency_key",
        ]
    );
    assert_eq!(swarm_v4_schema::EXPECTED_COLUMNS.len(), 1);
    assert_eq!(
        swarm_v4_schema::EXPECTED_COLUMNS[0].1,
        ["agent_id", "agent_json"]
    );
    assert_eq!(
        swarm_v4_schema::INDEX.columns,
        "agent_id, logical_id",
        "the filter index must follow agent_id with the paging key"
    );
}

#[test]
fn legacy_ddl_is_idempotent_but_new_ddl_does_not_adopt_objects() {
    assert!(CREATE_META_TABLE_SQL.contains("CREATE TABLE IF NOT EXISTS swarm_meta"));
    for sql in CREATE_TABLE_SQL {
        assert!(sql.starts_with("CREATE TABLE IF NOT EXISTS"), "{sql}");
    }
    for sql in CREATE_INDEX_SQL {
        assert!(sql.starts_with("CREATE INDEX IF NOT EXISTS"), "{sql}");
    }
    assert!(!vault_schema::DDL.contains("IF NOT EXISTS"));
    assert!(!swarm_v3_schema::DDL.contains("IF NOT EXISTS"));
    assert!(!swarm_v4_schema::DDL.contains("IF NOT EXISTS"));
    assert!(!swarm_v4_schema::DDL.contains("CONCURRENTLY"));
    assert!(!swarm_v4_schema::DDL.contains("DEFAULT 'root'"));
    assert!(!swarm_v5_schema::DDL.contains("IF NOT EXISTS"));
    assert!(!swarm_v5_schema::DDL.contains("CONCURRENTLY"));
    assert!(!swarm_v6_schema::DDL.contains("IF NOT EXISTS"));
    assert!(!swarm_v6_schema::DDL.contains("CONCURRENTLY"));
}

#[test]
fn only_the_v5_artifact_key_uses_explicit_c_collation() {
    let collated: Vec<&str> = swarm_v5_schema::DDL
        .lines()
        .filter(|line| line.contains("COLLATE"))
        .collect();
    assert_eq!(
        collated.len(),
        1,
        "ordinary TEXT columns must keep the server default collation: {collated:?}"
    );
    assert!(
        collated[0].contains("artifact_id") && collated[0].contains("COLLATE \"C\""),
        "only the artifact_id key cursor is pinned to C: {:?}",
        collated[0]
    );
}

#[test]
fn the_v4_backfill_literal_is_the_rust_default_attributes() {
    let parsed: crate::domain::SessionAgentAttributes =
        serde_json::from_str(swarm_v4_schema::BACKFILL_JSON).expect("backfill json");
    assert_eq!(parsed, crate::domain::SessionAgentAttributes::default());
    assert!(
        swarm_v4_schema::DDL.contains(swarm_v4_schema::BACKFILL_JSON),
        "the SQL literal and the Rust default must be the same JSON text"
    );
    let root = crate::domain::SessionAgentResource::from_snapshot("root", &parsed, None, &[], None);
    let value = serde_json::to_value(root).expect("serialize");
    assert_eq!(
        value["reasoning"],
        serde_json::json!({"effort": null, "summary": null})
    );
    assert_eq!(value["service_tier"], serde_json::json!("auto"));
}

#[test]
fn the_meta_table_is_a_singleton() {
    assert!(CREATE_META_TABLE_SQL.contains("singleton  SMALLINT PRIMARY KEY"));
    assert!(CREATE_META_TABLE_SQL.contains("CHECK (singleton = 0)"));
    assert!(CREATE_META_TABLE_SQL.contains("version    BIGINT NOT NULL"));
    assert!(CREATE_META_TABLE_SQL.contains("engine     TEXT   NOT NULL"));
    assert!(CREATE_META_TABLE_SQL.contains("contract   TEXT   NOT NULL"));
}

#[test]
fn item_ids_are_not_unique_but_seq_is() {
    let items = CREATE_TABLE_SQL
        .iter()
        .find(|sql| sql.contains("swarm_items"))
        .expect("items table");
    assert!(items.contains("PRIMARY KEY (logical_id, seq)"));
    assert!(
        !items.contains("UNIQUE"),
        "the item_id column must not carry a unique constraint: {items}"
    );
    assert!(CREATE_INDEX_SQL[0].contains("swarm_items_by_id ON swarm_items (logical_id, item_id)"));
}

#[test]
fn a_missing_authoritative_table_is_reported_not_repaired() {
    // `verify_authoritative_tables` runs on an initialized database; its input is
    // the catalog. Only `swarm_meta` describes a schema this build may repair
    // additively, so every other missing table is data loss.
    let tables: Vec<String> = ["swarm_meta", "swarm_sessions", "swarm_items"]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    assert_eq!(
        missing_tables(&tables, SchemaEpoch::V1),
        vec!["swarm_inputs", "swarm_bindings", "swarm_turns"],
        "the missing tables are named instead of being re-created"
    );
    let v1: Vec<String> = expected_columns(SchemaEpoch::V1)
        .map(|(table, _)| table.to_owned())
        .collect();
    assert!(missing_tables(&v1, SchemaEpoch::V1).is_empty());
    assert_eq!(
        missing_tables(&v1, SchemaEpoch::V2),
        [
            "swarm_vaults",
            "swarm_vault_credentials",
            "swarm_session_vault_mounts"
        ]
    );
    let v2: Vec<String> = expected_columns(SchemaEpoch::V2)
        .map(|(table, _)| table.to_owned())
        .collect();
    assert!(missing_tables(&v2, SchemaEpoch::V2).is_empty());
    assert_eq!(
        missing_tables(&v2, SchemaEpoch::V3),
        [
            "swarm_agents",
            "swarm_environment_templates",
            "swarm_automations",
            "swarm_automation_invocations"
        ]
    );
    let v3: Vec<String> = expected_columns(SchemaEpoch::V3)
        .map(|(table, _)| table.to_owned())
        .collect();
    assert!(missing_tables(&v3, SchemaEpoch::V3).is_empty());
    assert!(missing_tables(&v3, SchemaEpoch::V4).is_empty());
    assert_eq!(missing_tables(&v3, SchemaEpoch::V5), ["swarm_artifacts"]);
    let v4: Vec<String> = expected_columns(SchemaEpoch::V4)
        .map(|(table, _)| table.to_owned())
        .collect();
    assert!(missing_tables(&v4, SchemaEpoch::V4).is_empty());
    assert_eq!(missing_tables(&v4, SchemaEpoch::V5), ["swarm_artifacts"]);
    let v5: Vec<String> = expected_columns(SchemaEpoch::V5)
        .map(|(table, _)| table.to_owned())
        .collect();
    assert!(missing_tables(&v5, SchemaEpoch::V5).is_empty());
    assert_eq!(
        missing_tables(&v5, SchemaEpoch::V6),
        [
            "swarm_stores",
            "swarm_history_sessions",
            "swarm_memory_notes"
        ]
    );
}

mod migration {
    use super::super::*;
    use crate::store::postgres::test_fixture::{input, session, TestSchema};
    use crate::store::{InputPut, SwarmStateStore, SwarmStore};

    pub(super) const LEGACY_CREATED_AT: &str = "2026-01-02T00:00:00Z";

    /// Insert a session through the **old** column list. The current
    /// `swarm_upsert_session` references v4 columns that a v1/v2/v3 fixture does
    /// not have, so migration fixtures cannot use the port.
    pub(super) async fn insert_legacy_session(
        pool: &sqlx::PgPool,
        row: &crate::store::SwarmSessionRow,
    ) {
        let mcp = crate::domain::McpToolSpec::encode_declaration(&row.mcp_tools)
            .expect("canonical mcp json");
        let environment = serde_json::to_string(&row.environment).expect("environment json");
        let metadata = (!row.metadata.is_empty())
            .then(|| serde_json::to_string(&row.metadata).expect("metadata json"));
        let prompt_cache = row
            .prompt_cache_options
            .map(|options| serde_json::to_string(&options).expect("prompt cache json"));
        sqlx::query(
            "INSERT INTO swarm_sessions (
                logical_id, root_session_id, actor_key, cwd, state, model, instructions,
                mcp_json, environment_json, metadata_json, prompt_cache_options_json,
                created_at, last_activity_at, last_item_seq)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(row.logical_id.clone())
        .bind(row.root_session_id.clone())
        .bind(row.actor_key.clone())
        .bind(row.cwd.clone())
        .bind(row.state.as_str())
        .bind(row.model.clone())
        .bind(row.instructions.clone())
        .bind(mcp)
        .bind(environment)
        .bind(metadata)
        .bind(prompt_cache)
        .bind(row.created_at.clone())
        .bind(row.last_activity_at.clone())
        .bind(row.last_item_seq as i64)
        .execute(pool)
        .await
        .expect("legacy session insert");
    }

    pub(super) async fn install_v1(fixture: &TestSchema) {
        let pool = fixture.pool().await;
        let mut tx = pool.begin().await.expect("旧版本事务");
        create_v1_schema(&mut tx).await.expect("仅 v1 DDL");
        sqlx::query(PIN_VERSION_SQL)
            .bind(LEGACY_SCHEMA_VERSION)
            .bind(SWARM_STATE_ENGINE)
            .bind(SWARM_STATE_CONTRACT)
            .bind(LEGACY_CREATED_AT)
            .execute(&mut *tx)
            .await
            .expect("登记 v1");
        tx.commit().await.expect("提交 v1 fixture");
        pool.close().await;
    }

    pub(super) async fn install_v2(fixture: &TestSchema) {
        let pool = fixture.pool().await;
        let mut tx = pool.begin().await.expect("旧版本事务");
        create_v1_schema(&mut tx).await.expect("v1 DDL");
        vault_schema::create(&mut tx).await.expect("Vault DDL");
        sqlx::query(PIN_VERSION_SQL)
            .bind(V2_SCHEMA_VERSION)
            .bind(SWARM_STATE_ENGINE)
            .bind(SWARM_STATE_CONTRACT)
            .bind(LEGACY_CREATED_AT)
            .execute(&mut *tx)
            .await
            .expect("登记 v2");
        tx.commit().await.expect("提交 v2 fixture");
        pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires PERI_TEST_POSTGRES_URL"]
    async fn concurrent_v1_opens_add_vaults_once_without_rewriting_state_or_meta() {
        let Some(fixture) = TestSchema::create_with_options(Some(
            "-c default_transaction_isolation=repeatable\\ read",
        ))
        .await
        else {
            return;
        };
        let pool = fixture.pool().await;
        let isolation: String = sqlx::query_scalar("SHOW default_transaction_isolation")
            .fetch_one(&pool)
            .await
            .expect("测试隔离级别");
        assert_eq!(isolation, "repeatable read");
        pool.close().await;
        install_v1(&fixture).await;
        let config = fixture.config();
        let legacy = SwarmStateStore::connect(&config)
            .await
            .expect("连接未迁移的 v1");
        let expected_session = session("legacy", "/workspace");
        let pool = fixture.pool().await;
        insert_legacy_session(&pool, &expected_session).await;
        pool.close().await;
        let receipt = input("legacy", "legacy-input", "legacy-fingerprint");
        assert!(matches!(
            legacy.swarm_put_input(receipt.clone()).await,
            Ok(InputPut::Inserted)
        ));
        legacy.close().await.expect("关闭旧连接");

        let pool = fixture.pool().await;
        // 用触发器统计实际 UPDATE 次数，验证并行打开不会重复迁移。
        sqlx::raw_sql(
            "CREATE TABLE meta_update_count(n BIGINT);
             CREATE FUNCTION record_meta_update() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN INSERT INTO meta_update_count VALUES (NEW.version); RETURN NEW; END $$;
             CREATE TRIGGER count_meta_update AFTER UPDATE ON swarm_meta
                FOR EACH ROW EXECUTE FUNCTION record_meta_update()",
        )
        .execute(&pool)
        .await
        .expect("迁移计数器");
        let (a, b) = tokio::join!(
            SwarmStateStore::open(&config),
            SwarmStateStore::open(&config)
        );
        let a = a.expect("副本 A 打开");
        let b = b.expect("副本 B 打开");
        assert_eq!(
            b.swarm_get_session("legacy").await.expect("会话读回"),
            Some(expected_session)
        );
        assert_eq!(
            b.swarm_get_input("legacy", "legacy-input")
                .await
                .expect("收据读回"),
            Some(receipt)
        );
        let updates: Vec<i64> = sqlx::query_scalar("SELECT n FROM meta_update_count")
            .fetch_all(&pool)
            .await
            .expect("迁移次数");
        assert_eq!(updates, [6], "1→6 is one UPDATE of the identity row");
        let created: String = sqlx::query_scalar("SELECT created_at FROM swarm_meta")
            .fetch_one(&pool)
            .await
            .expect("原身份时间");
        assert_eq!(created, LEGACY_CREATED_AT);
        assert_eq!(
            fixture.meta().await,
            [(6, SWARM_STATE_ENGINE.into(), SWARM_STATE_CONTRACT.into())]
        );
        a.close().await.expect("关闭副本 A");
        b.close().await.expect("关闭副本 B");
        pool.close().await;
        fixture.close().await;
    }

    #[tokio::test]
    #[ignore = "requires PERI_TEST_POSTGRES_URL"]
    async fn v2_opens_add_v3_and_v4_objects_and_keep_old_rows() {
        let Some(fixture) = TestSchema::create().await else {
            return;
        };
        install_v2(&fixture).await;
        let config = fixture.config();
        let expected_session = session("legacy", "/workspace");
        let pool = fixture.pool().await;
        insert_legacy_session(&pool, &expected_session).await;
        pool.close().await;

        let before = fixture.relations().await;
        let store = SwarmStateStore::open(&config).await.expect("v2 → v6");
        assert_eq!(
            store.swarm_get_session("legacy").await.expect("会话读回"),
            Some(expected_session),
            "迁移不改写旧行"
        );
        let after = fixture.relations().await;
        for table in [
            "swarm_agents",
            "swarm_environment_templates",
            "swarm_automations",
            "swarm_automation_invocations",
            "swarm_artifacts",
            "swarm_stores",
            "swarm_history_sessions",
            "swarm_memory_notes",
        ] {
            assert!(
                after
                    .iter()
                    .any(|(kind, name)| (kind == "r" || kind == "p") && name == table),
                "missing migrated table {table}"
            );
        }
        assert_eq!(
            after
                .iter()
                .filter(|(_, name)| name == "swarm_sessions")
                .count(),
            before
                .iter()
                .filter(|(_, name)| name == "swarm_sessions")
                .count(),
            "v1 tables are not re-created"
        );
        assert_eq!(
            fixture.meta().await,
            [(6, SWARM_STATE_ENGINE.into(), SWARM_STATE_CONTRACT.into())]
        );
        store.close().await.expect("close");
        fixture.close().await;
    }

    #[tokio::test]
    #[ignore = "requires PERI_TEST_POSTGRES_URL"]
    async fn v1_refuses_reserved_names_before_altering_catalog_or_version() {
        let Some(fixture) = TestSchema::create().await else {
            return;
        };
        install_v1(&fixture).await;
        for (create, drop) in [
            (
                "CREATE TABLE swarm_vaults (foreign_id TEXT)",
                "DROP TABLE swarm_vaults",
            ),
            (
                "CREATE INDEX swarm_vault_credentials_by_vault ON swarm_sessions(logical_id)",
                "DROP INDEX swarm_vault_credentials_by_vault",
            ),
        ] {
            fixture.execute(create).await;
            let before = fixture.relations().await;
            let error = SwarmStateStore::open(&fixture.config())
                .await
                .expect_err("拒绝接管 v2 同名对象");
            assert!(
                matches!(error, SwarmStateError::Schema(detail) if detail.contains("reserved v2 Vault relation"))
            );
            assert_eq!(fixture.relations().await, before);
            assert_eq!(fixture.meta().await[0].0, 1);
            fixture.execute(drop).await;
        }
        fixture.close().await;
    }

    #[tokio::test]
    #[ignore = "requires PERI_TEST_POSTGRES_URL"]
    async fn v1_refuses_reserved_v3_names_before_altering_catalog_or_version() {
        let Some(fixture) = TestSchema::create().await else {
            return;
        };
        install_v1(&fixture).await;
        for (create, drop) in [
            (
                "CREATE TABLE swarm_agents (foreign_id TEXT)",
                "DROP TABLE swarm_agents",
            ),
            (
                "CREATE INDEX swarm_automations_due ON swarm_sessions(logical_id)",
                "DROP INDEX swarm_automations_due",
            ),
        ] {
            fixture.execute(create).await;
            let before = fixture.relations().await;
            let error = SwarmStateStore::open(&fixture.config())
                .await
                .expect_err("拒绝接管 v3 同名对象");
            assert!(
                matches!(error, SwarmStateError::Schema(detail) if detail.contains("reserved v3 Agents relation"))
            );
            assert_eq!(fixture.relations().await, before);
            assert_eq!(fixture.meta().await[0].0, 1);
            fixture.execute(drop).await;
        }
        fixture.close().await;
    }

    #[tokio::test]
    #[ignore = "requires PERI_TEST_POSTGRES_URL"]
    async fn v1_ddl_and_version_roll_back_together_when_version_write_fails() {
        let Some(fixture) = TestSchema::create().await else {
            return;
        };
        install_v1(&fixture).await;
        fixture
            .execute("ALTER TABLE swarm_meta ADD CHECK (version = 1)")
            .await;
        let before = fixture.relations().await;
        let error = SwarmStateStore::open(&fixture.config())
            .await
            .expect_err("版本更新必须失败");
        assert!(
            matches!(error, SwarmStateError::Schema(detail) if detail.contains("advance schema version"))
        );
        assert_eq!(
            fixture.relations().await,
            before,
            "失败前执行的新 DDL 必须全回滚"
        );
        assert_eq!(fixture.meta().await[0].0, 1);
        fixture.close().await;
    }

    #[tokio::test]
    #[ignore = "requires PERI_TEST_POSTGRES_URL"]
    async fn v4_open_only_repairs_a_missing_vault_index_and_rejects_drift() {
        let Some(fixture) = TestSchema::create().await else {
            return;
        };
        fixture.store().await.close().await.expect("关闭 v4 连接");
        fixture
            .execute("DROP INDEX swarm_vault_credentials_by_vault")
            .await;
        fixture
            .store()
            .await
            .close()
            .await
            .expect("缺失的派生索引可补建");
        assert!(fixture
            .relations()
            .await
            .iter()
            .any(|(kind, name)| kind == "i" && name == "swarm_vault_credentials_by_vault"));
        for (break_shape, expected_error, restore) in [
            ("DROP INDEX swarm_vault_credentials_by_vault; CREATE INDEX swarm_vault_credentials_by_vault ON swarm_vault_credentials(id)",
                "invalid index: swarm_vault_credentials_by_vault", "DROP INDEX swarm_vault_credentials_by_vault"),
            ("ALTER TABLE swarm_vault_credentials ALTER COLUMN ciphertext DROP NOT NULL",
                "missing Vault NOT NULL constraint", "ALTER TABLE swarm_vault_credentials ALTER COLUMN ciphertext SET NOT NULL"),
            ("ALTER TABLE swarm_session_vault_mounts DROP CONSTRAINT swarm_session_vault_mounts_logical_id_fkey",
                "invalid Vault constraint", "ALTER TABLE swarm_session_vault_mounts ADD FOREIGN KEY (logical_id) REFERENCES swarm_sessions(logical_id) ON DELETE CASCADE"),
            ("ALTER TABLE swarm_session_vault_mounts DROP COLUMN allowed_domains",
                "swarm_session_vault_mounts.allowed_domains", "SELECT 1"),
            ("DROP TABLE swarm_session_vault_mounts", "swarm_session_vault_mounts (table)", "SELECT 1"),
        ] {
            fixture.execute(break_shape).await;
            let before = fixture.relations().await;
            let error = SwarmStateStore::open(&fixture.config()).await.expect_err("权威对象或索引定义不符，拒绝启动");
            assert!(matches!(error, SwarmStateError::Schema(detail) if detail.contains(expected_error)));
            assert_eq!(fixture.relations().await, before, "校验失败不应修复或建新对象");
            assert_eq!(fixture.meta().await[0].0, 6);
            fixture.execute(restore).await;
        }
        fixture.close().await;
    }

    #[tokio::test]
    #[ignore = "requires PERI_TEST_POSTGRES_URL"]
    async fn v4_open_repairs_a_missing_v3_index_and_rejects_v3_drift() {
        let Some(fixture) = TestSchema::create().await else {
            return;
        };
        fixture.store().await.close().await.expect("关闭 v4 连接");
        fixture
            .execute("DROP INDEX swarm_automation_invocations_occurrence")
            .await;
        fixture
            .store()
            .await
            .close()
            .await
            .expect("缺失的 v3 派生索引可补建");
        assert!(fixture
            .relations()
            .await
            .iter()
            .any(|(kind, name)| kind == "i" && name == "swarm_automation_invocations_occurrence"));
        for (break_shape, expected_error, restore) in [
            (
                "ALTER TABLE swarm_agents ALTER COLUMN model DROP NOT NULL",
                "missing v3 NOT NULL constraint",
                "ALTER TABLE swarm_agents ALTER COLUMN model SET NOT NULL",
            ),
            (
                "ALTER TABLE swarm_automations DROP CONSTRAINT swarm_automations_target_agent_id_fkey",
                "invalid v3 constraint",
                "ALTER TABLE swarm_automations ADD FOREIGN KEY (target_agent_id) REFERENCES swarm_agents(id) ON DELETE RESTRICT",
            ),
            (
                "ALTER TABLE swarm_agents DROP COLUMN experimental",
                "swarm_agents.experimental",
                "ALTER TABLE swarm_agents ADD COLUMN experimental JSONB NOT NULL",
            ),
        ] {
            fixture.execute(break_shape).await;
            let before = fixture.relations().await;
            let error = SwarmStateStore::open(&fixture.config())
                .await
                .expect_err("v3 权威对象或约束不符，拒绝启动");
            assert!(
                matches!(error, SwarmStateError::Schema(ref detail) if detail.contains(expected_error)),
                "{error:?}"
            );
            assert_eq!(fixture.relations().await, before, "校验失败不应修复或建新对象");
            assert_eq!(fixture.meta().await[0].0, 6);
            fixture.execute(restore).await;
        }
        fixture.close().await;
    }
}
