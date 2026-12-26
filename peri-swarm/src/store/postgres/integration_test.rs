//! Schema and session contract tests for the PostgreSQL state store.
//!
//! The fixture (private schema per test, sample rows) lives in
//! [`super::test_fixture`]. These tests pin the fail-closed initializer and the
//! session/listing/receipt semantics; item, turn and binding contracts are in
//! [`super::contract_test`].

use std::collections::BTreeMap;

use crate::domain::{ItemOrder, SessionState, SessionsWindow};
use crate::store::{InputPut, StoreError, SwarmSessionPatch, SwarmStore};

use super::test_fixture::{current_schema, input, quote, session, TestSchema};
use super::{SwarmStateError, SwarmStateStore, SWARM_STATE_SCHEMA_VERSION};

// ── schema ──────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn first_open_creates_the_owned_schema() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;

    let mut tables: Vec<String> = fixture
        .relations()
        .await
        .into_iter()
        .filter(|(kind, _)| kind == "r" || kind == "p")
        .map(|(_, name)| name)
        .collect();
    tables.sort();
    assert_eq!(
        tables,
        vec![
            "swarm_agents",
            "swarm_artifacts",
            "swarm_automation_invocations",
            "swarm_automations",
            "swarm_bindings",
            "swarm_environment_templates",
            "swarm_history_sessions",
            "swarm_inputs",
            "swarm_items",
            "swarm_memory_notes",
            "swarm_meta",
            "swarm_session_vault_mounts",
            "swarm_sessions",
            "swarm_stores",
            "swarm_turns",
            "swarm_vault_credentials",
            "swarm_vaults",
        ],
        "状态库只拥有十七张 Swarm 表"
    );

    let pool = fixture.pool().await;
    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT idx.relname::text FROM pg_catalog.pg_index i
         JOIN pg_catalog.pg_class idx ON idx.oid = i.indexrelid
         WHERE idx.relnamespace = current_schema()::regnamespace
           AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint c
                WHERE c.conindid = i.indexrelid AND c.conrelid = i.indrelid
                  AND c.contype IN ('p', 'u', 'x'))
         ORDER BY idx.relname",
    )
    .fetch_all(&pool)
    .await
    .expect("显式索引");
    assert_eq!(
        indexes,
        [
            "swarm_artifacts_by_idempotency",
            "swarm_artifacts_by_session",
            "swarm_artifacts_by_sha256",
            "swarm_automation_invocations_occurrence",
            "swarm_automation_invocations_queue",
            "swarm_automations_by_target_agent",
            "swarm_automations_by_target_session",
            "swarm_automations_due",
            "swarm_history_by_session",
            "swarm_history_by_store",
            "swarm_items_by_id",
            "swarm_notes_by_store",
            "swarm_sessions_by_agent_id",
            "swarm_stores_by_kind",
            "swarm_turns_by_created",
            "swarm_vault_credentials_by_vault"
        ]
    );
    pool.close().await;

    assert_eq!(
        fixture.meta().await,
        vec![(
            SWARM_STATE_SCHEMA_VERSION,
            "postgres".to_owned(),
            "peri.swarm.postgres/v1".to_owned()
        )],
        "swarm_meta holds exactly this build's identity"
    );

    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn reopening_repairs_derived_objects_and_keeps_the_identity() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    let identity = fixture.meta().await;
    store.close().await.expect("close");

    // A dropped index is a derived object: it is re-created. The identity row is
    // never rewritten.
    fixture.execute("DROP INDEX swarm_items_by_id").await;
    let store = fixture.store().await;
    assert_eq!(fixture.meta().await, identity, "identity is not rewritten");
    let tables = fixture.relations().await;
    assert!(
        tables
            .iter()
            .any(|(kind, name)| (kind == "i" || kind == "I") && name == "swarm_items_by_id"),
        "the missing index is re-created: {tables:?}"
    );
    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn a_missing_authoritative_table_fails_closed_instead_of_recreating_it() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    store
        .swarm_upsert_session(session("logical-1", "/workspace/a"))
        .await
        .expect("seed");
    store
        .swarm_put_input(input("logical-1", "input-1", "fp"))
        .await
        .expect("receipt");
    store.close().await.expect("close");

    // Dropping an authoritative table is data loss. Re-creating it empty would
    // silently drop the idempotency receipt, so opening must fail.
    fixture.execute("DROP TABLE swarm_inputs").await;
    let error = SwarmStateStore::open(&fixture.config())
        .await
        .expect_err("a missing authoritative table must fail closed");
    let SwarmStateError::Schema(detail) = &error else {
        panic!("unexpected class: {error:?}");
    };
    assert!(detail.contains("swarm_inputs"), "{detail}");
    assert!(detail.contains("Restore"), "{detail}");
    assert!(
        !fixture
            .relations()
            .await
            .iter()
            .any(|(_, name)| name == "swarm_inputs"),
        "the open must not re-create the table"
    );

    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn a_missing_authoritative_column_fails_closed() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    store.close().await.expect("close");
    fixture
        .execute("ALTER TABLE swarm_sessions DROP COLUMN metadata_json")
        .await;
    let error = SwarmStateStore::open(&fixture.config())
        .await
        .expect_err("a missing authoritative column must fail closed");
    assert!(
        matches!(&error, SwarmStateError::Schema(detail) if detail.contains("swarm_sessions.metadata_json")),
        "{error:?}"
    );
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn a_newer_schema_version_fails_closed() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    store.close().await.expect("close");
    fixture.execute("UPDATE swarm_meta SET version = 7").await;

    let error = SwarmStateStore::open(&fixture.config())
        .await
        .expect_err("version 7 must not be accepted");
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
    assert!(
        error.to_string().contains("PERI_SWARM_STATE_STORE"),
        "the error must tell the operator what to do: {error}"
    );
    assert_eq!(
        fixture.meta().await,
        vec![(
            7,
            "postgres".to_owned(),
            "peri.swarm.postgres/v1".to_owned()
        )],
        "a rejected identity is left untouched"
    );
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn a_non_empty_schema_is_never_adopted() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    fixture
        .execute("CREATE TABLE foreign_table (id integer)")
        .await;
    let error = SwarmStateStore::open(&fixture.config())
        .await
        .expect_err("a non-empty schema must not be initialized");
    let SwarmStateError::Schema(detail) = &error else {
        panic!("unexpected class: {error:?}");
    };
    assert!(detail.contains("not empty"), "{detail}");
    assert!(detail.contains("foreign_table"), "{detail}");
    assert!(
        !fixture
            .relations()
            .await
            .iter()
            .any(|(_, name)| name == "swarm_sessions"),
        "nothing may be created in a foreign schema"
    );
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn the_peri_session_schema_is_never_adopted() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    fixture
        .execute("CREATE TABLE peri_store_meta (singleton bigint PRIMARY KEY)")
        .await;
    let error = SwarmStateStore::open(&fixture.config())
        .await
        .expect_err("the session schema must not be adopted");
    let SwarmStateError::Schema(detail) = &error else {
        panic!("unexpected class: {error:?}");
    };
    assert!(detail.contains("Peri session store"), "{detail}");
    assert!(detail.contains("different database"), "{detail}");
    fixture.close().await;
}

// ── sessions ────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn session_rows_round_trip_and_guard_their_identity() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    let row = session("logical-1", "/workspace/a");
    store
        .swarm_upsert_session(row.clone())
        .await
        .expect("insert");
    assert_eq!(
        store.swarm_get_session("logical-1").await.expect("read"),
        Some(row.clone()),
        "every column round-trips"
    );

    // Same identity, new state: the upsert replaces the mutable fields.
    let mut updated = row.clone();
    updated.state = SessionState::Running;
    updated.last_item_seq = 3;
    store
        .swarm_upsert_session(updated.clone())
        .await
        .expect("update in place");
    assert_eq!(
        store.swarm_get_session("logical-1").await.expect("read"),
        Some(updated.clone())
    );

    // Same logical id, different cwd: 0 rows, reported as a conflict.
    let mut moved = row.clone();
    moved.cwd = "/workspace/b".to_owned();
    let conflict = store
        .swarm_upsert_session(moved)
        .await
        .expect_err("identity conflict");
    assert!(matches!(conflict, StoreError::Conflict(_)), "{conflict:?}");

    // A second logical id claiming the root session id is a unique violation.
    let mut stolen = session("logical-2", "/workspace/a");
    stolen.root_session_id = row.root_session_id.clone();
    let conflict = store
        .swarm_upsert_session(stolen)
        .await
        .expect_err("duplicate root session id");
    assert!(matches!(conflict, StoreError::Conflict(_)), "{conflict:?}");

    // `sessions.update` replaces only the fields it carries.
    store
        .swarm_patch_session(SwarmSessionPatch {
            logical_id: "logical-1".to_owned(),
            model: Some("other-model".to_owned()),
            mcp_tools: Some(Vec::new()),
            metadata: Some(BTreeMap::new()),
            prompt_cache_options: Some(None),
            last_activity_at: None,
        })
        .await
        .expect("patch");
    let patched = store
        .swarm_get_session("logical-1")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(patched.model.as_deref(), Some("other-model"));
    assert!(patched.mcp_tools.is_empty());
    assert!(patched.metadata.is_empty());
    assert_eq!(patched.state, SessionState::Running);
    assert_eq!(patched.last_item_seq, 3);
    assert_eq!(patched.agent_id, "root");
    assert_eq!(
        patched.agent,
        crate::domain::SessionAgentAttributes::default()
    );
    assert_eq!(patched.instructions.as_deref(), Some("be concise"));

    // A patch of an absent row is NotFound rather than a silent no-op.
    let missing = store
        .swarm_patch_session(SwarmSessionPatch {
            logical_id: "logical-absent".to_owned(),
            model: Some("other-model".to_owned()),
            mcp_tools: None,
            metadata: None,
            prompt_cache_options: None,
            last_activity_at: None,
        })
        .await
        .expect_err("absent row");
    assert!(matches!(missing, StoreError::NotFound(_)), "{missing:?}");

    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn session_agent_snapshot_is_frozen_and_patch_changes_only_effective_fields() {
    let fixture = TestSchema::create_required().await;
    let store = fixture.store().await;
    let mut row = session("saved", "/workspace/saved");
    row.agent_id = "agent_saved".to_owned();
    row.agent.name = Some("Saved".to_owned());
    row.agent.reasoning.effort = Some(crate::domain::ReasoningEffort::High);
    row.agent.service_tier = crate::domain::ServiceTier::Flex;
    store
        .swarm_upsert_session(row.clone())
        .await
        .expect("insert snapshot");
    assert_eq!(
        store.swarm_get_session("saved").await.expect("read"),
        Some(row.clone()),
        "identity and attributes round-trip"
    );

    let mut changed = row.clone();
    changed.agent.name = Some("Renamed".to_owned());
    let conflict = store
        .swarm_upsert_session(changed)
        .await
        .expect_err("upsert cannot replace a frozen snapshot");
    assert!(matches!(conflict, StoreError::Conflict(_)), "{conflict:?}");
    assert_eq!(
        store.swarm_get_session("saved").await.expect("read"),
        Some(row.clone())
    );

    let replacement = vec![crate::domain::McpToolSpec::new(
        "other",
        "https://mcp.example.test/v2",
    )];
    store
        .swarm_patch_session(SwarmSessionPatch {
            logical_id: "saved".to_owned(),
            model: Some("model-next".to_owned()),
            mcp_tools: Some(replacement.clone()),
            metadata: None,
            prompt_cache_options: None,
            last_activity_at: None,
        })
        .await
        .expect("patch model and tools");
    let patched = store
        .swarm_get_session("saved")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(patched.model.as_deref(), Some("model-next"));
    assert_eq!(patched.mcp_tools, replacement);
    assert_eq!(patched.agent_id, row.agent_id);
    assert_eq!(patched.agent, row.agent);
    assert_eq!(patched.instructions, row.instructions);
    let resource = patched.agent_resource();
    assert_eq!(resource.id, "agent_saved");
    assert_eq!(resource.name.as_deref(), Some("Saved"));
    assert_eq!(resource.model, "model-next");
    assert_eq!(resource.tools.len(), 1);
    assert_eq!(resource.tools[0].server_label, "other");

    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn session_lists_page_by_id_and_filter_metadata() {
    let fixture = TestSchema::create_required().await;
    let store = fixture.store().await;
    for index in 1..=3 {
        let mut row = session(&format!("logical-{index}"), "/workspace/a");
        row.metadata = BTreeMap::from([(
            "tenant".to_owned(),
            if index == 2 { "other" } else { "acme" }.to_owned(),
        )]);
        row.agent_id = if index == 1 {
            "root".to_owned()
        } else {
            "agent_saved".to_owned()
        };
        row.agent.name = (index != 1).then(|| format!("Saved {index}"));
        store.swarm_upsert_session(row).await.expect("seed");
    }

    let page = store
        .swarm_list_sessions(&SessionsWindow {
            order: ItemOrder::Asc,
            after: None,
            limit: 2,
            agent_id: None,
            metadata: BTreeMap::new(),
        })
        .await
        .expect("ascending page");
    let ids: Vec<&str> = page.iter().map(|row| row.logical_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["logical-1", "logical-2", "logical-3"],
        "the store returns limit + 1 rows so the caller can derive has_more"
    );

    let next = store
        .swarm_list_sessions(&SessionsWindow {
            order: ItemOrder::Asc,
            after: Some("logical-2".to_owned()),
            limit: 2,
            agent_id: None,
            metadata: BTreeMap::new(),
        })
        .await
        .expect("second page");
    assert_eq!(
        next.iter()
            .map(|row| row.logical_id.as_str())
            .collect::<Vec<_>>(),
        vec!["logical-3"]
    );

    let filtered = store
        .swarm_list_sessions(&SessionsWindow {
            order: ItemOrder::Desc,
            after: None,
            limit: 10,
            agent_id: None,
            metadata: BTreeMap::from([("tenant".to_owned(), "acme".to_owned())]),
        })
        .await
        .expect("metadata filter");
    assert_eq!(
        filtered
            .iter()
            .map(|row| row.logical_id.as_str())
            .collect::<Vec<_>>(),
        vec!["logical-3", "logical-1"],
        "only sessions whose metadata matches are listed"
    );

    // The identity filter is an exact snapshot equality, ANDed with metadata.
    let saved = store
        .swarm_list_sessions(&SessionsWindow {
            order: ItemOrder::Asc,
            after: None,
            limit: 10,
            agent_id: Some("agent_saved".to_owned()),
            metadata: BTreeMap::new(),
        })
        .await
        .expect("saved filter");
    assert_eq!(
        saved
            .iter()
            .map(|row| row.logical_id.as_str())
            .collect::<Vec<_>>(),
        vec!["logical-2", "logical-3"]
    );
    let saved_acme = store
        .swarm_list_sessions(&SessionsWindow {
            order: ItemOrder::Desc,
            after: None,
            limit: 10,
            agent_id: Some("agent_saved".to_owned()),
            metadata: BTreeMap::from([("tenant".to_owned(), "acme".to_owned())]),
        })
        .await
        .expect("metadata AND identity");
    assert_eq!(
        saved_acme
            .iter()
            .map(|row| row.logical_id.as_str())
            .collect::<Vec<_>>(),
        vec!["logical-3"]
    );
    let root = store
        .swarm_list_sessions(&SessionsWindow {
            order: ItemOrder::Asc,
            after: None,
            limit: 10,
            agent_id: Some("root".to_owned()),
            metadata: BTreeMap::new(),
        })
        .await
        .expect("root filter");
    assert_eq!(
        root.iter()
            .map(|row| row.logical_id.as_str())
            .collect::<Vec<_>>(),
        vec!["logical-1"]
    );

    // Unknown, deleted and empty ids select nothing without a registry check.
    for agent_id in ["agent_deleted", ""] {
        let page = store
            .swarm_list_sessions(&SessionsWindow {
                order: ItemOrder::Asc,
                after: None,
                limit: 10,
                agent_id: Some(agent_id.to_owned()),
                metadata: BTreeMap::new(),
            })
            .await
            .expect("unknown filter");
        assert!(page.is_empty(), "{agent_id:?} must select no rows");
    }

    // The cursor is applied after the filter: no skipped or duplicated rows.
    let mut seen = Vec::new();
    let mut after = None;
    for _ in 0..3 {
        let page = store
            .swarm_list_sessions(&SessionsWindow {
                order: ItemOrder::Asc,
                after: after.clone(),
                limit: 1,
                agent_id: Some("agent_saved".to_owned()),
                metadata: BTreeMap::new(),
            })
            .await
            .expect("filtered page");
        if page.is_empty() {
            break;
        }
        after = Some(page.last().expect("row").logical_id.clone());
        seen.extend(page.into_iter().map(|row| row.logical_id));
    }
    assert_eq!(seen, vec!["logical-2", "logical-3"]);

    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn saved_agent_filter_is_applied_before_the_page_limit() {
    let fixture = TestSchema::create_required().await;
    let store = fixture.store().await;
    // The root rows sit at the head of the id order, so a "page first, filter
    // after" implementation would return too few (or no) saved rows here.
    for index in 0..6 {
        let mut row = session(&format!("logical-{index:02}"), "/workspace/a");
        if index % 2 == 1 {
            row.agent_id = "agent_saved".to_owned();
            row.agent.name = Some(format!("Saved {index}"));
        }
        store.swarm_upsert_session(row).await.expect("seed");
    }
    let window = |after: Option<String>, limit: u32| SessionsWindow {
        order: ItemOrder::Asc,
        after,
        limit,
        agent_id: Some("agent_saved".to_owned()),
        metadata: BTreeMap::new(),
    };

    let first = store
        .swarm_list_sessions(&window(None, 2))
        .await
        .expect("first filtered page");
    assert_eq!(
        first
            .iter()
            .map(|row| row.logical_id.as_str())
            .collect::<Vec<_>>(),
        vec!["logical-01", "logical-03", "logical-05"],
        "the filter selects first and the store then returns limit + 1 rows"
    );

    // The caller keeps `limit` rows and pages from the last accepted id.
    let page = &first[..2];
    let next = store
        .swarm_list_sessions(&window(Some(page[1].logical_id.clone()), 2))
        .await
        .expect("second filtered page");
    assert_eq!(
        next.iter()
            .map(|row| row.logical_id.as_str())
            .collect::<Vec<_>>(),
        vec!["logical-05"]
    );

    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn saved_agent_filter_plan_uses_the_agent_index() {
    let fixture = TestSchema::create_required().await;
    let store = fixture.store().await;
    for index in 0..300 {
        let mut row = session(&format!("logical-{index:04}"), "/workspace/a");
        row.agent_id = if index % 2 == 0 {
            "agent_saved".to_owned()
        } else {
            "agent_other".to_owned()
        };
        row.agent.name = Some(format!("Saved {index}"));
        store.swarm_upsert_session(row).await.expect("seed");
    }

    let sql = super::sql::session_list_sql(ItemOrder::Asc, true, 0);
    let pool = fixture.pool().await;
    // `SET` is session-scoped: the plan observation must use the same checked-out
    // connection, not an arbitrary pool member.
    let mut connection = pool.acquire().await.expect("connection");
    sqlx::query("SET enable_seqscan = off")
        .execute(&mut *connection)
        .await
        .expect("disable seq scan for the observation");
    let plan: Vec<serde_json::Value> =
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN (FORMAT JSON) {sql}")))
            .bind("")
            .bind(11_i64)
            .bind("agent_saved")
            .fetch_all(&mut *connection)
            .await
            .expect("explain");
    let plan = serde_json::to_string(&plan).expect("plan text");
    assert!(
        plan.contains("swarm_sessions_by_agent_id"),
        "the bound equality and logical_id keyset must be indexable: {plan}"
    );
    sqlx::query("RESET enable_seqscan")
        .execute(&mut *connection)
        .await
        .expect("restore planner");
    drop(connection);

    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn inputs_are_insert_if_absent() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    store
        .swarm_upsert_session(session("logical-1", "/workspace/a"))
        .await
        .expect("seed");

    let receipt = input("logical-1", "input-1", "fingerprint-1");
    assert_eq!(
        store
            .swarm_put_input(receipt.clone())
            .await
            .expect("insert"),
        InputPut::Inserted
    );
    match store
        .swarm_put_input(input("logical-1", "input-1", "fingerprint-2"))
        .await
        .expect("replay")
    {
        InputPut::Existing(existing) => {
            assert_eq!(
                existing.fingerprint, "fingerprint-1",
                "the first receipt wins and is returned to the caller"
            );
        }
        other => panic!("expected the existing receipt, got {other:?}"),
    }
    assert_eq!(
        store
            .swarm_get_input("logical-1", "input-1")
            .await
            .expect("read"),
        Some(receipt)
    );

    store.close().await.expect("close");
    fixture.close().await;
}

// ── commit boundary ─────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn a_write_that_never_reaches_commit_is_rolled_back() {
    let Some(fixture) = TestSchema::create().await else {
        return;
    };
    let store = fixture.store().await;
    let pool = fixture.pool().await;
    let schema = current_schema(&pool).await;
    let insert = format!(
        "INSERT INTO {}.swarm_inputs (logical_id, input_id, fingerprint, state, created_at)
         VALUES ('logical-1', 'input-1', 'fp', 'accepted', '2026-01-01T00:00:00Z')",
        quote(&schema)
    );

    // The pre-commit phase times out after the insert ran inside the
    // transaction: the transaction is dropped (rolled back), so the row must
    // never become visible — that is what makes a retry safe.
    let outcome = super::budget::within_batch_for(
        std::time::Duration::from_millis(50),
        "append_items",
        async {
            let mut transaction = pool.begin().await.expect("begin");
            sqlx::query(sqlx::AssertSqlSafe(insert.clone()))
                .execute(&mut *transaction)
                .await
                .expect("insert");
            peri_time::sleep(std::time::Duration::from_millis(200)).await;
            Ok::<_, crate::store::StoreError>(transaction)
        },
    )
    .await;
    let error = outcome.expect_err("the budget must expire");
    assert!(error.to_string().contains("nothing was applied"), "{error}");
    assert_eq!(
        fixture.count("swarm_inputs").await,
        0,
        "an uncommitted write is invisible to every other connection"
    );

    // A commit inside its budget still works. A *stuck* COMMIT cannot be produced
    // here: tokio polls the inner future first, so a local commit finishes on its
    // first poll and never trips a short budget; `commit_outcome_unknown` pins
    // that branch's text in the unit tests instead.
    let transaction = pool.begin().await.expect("begin");
    super::commit_with_budget(
        std::time::Duration::from_secs(10),
        "append_items",
        transaction,
    )
    .await
    .expect("commit");

    pool.close().await;
    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn artifact_writes_and_replays_are_bound_to_the_same_root() {
    use crate::store::ArtifactStore;
    let fixture = TestSchema::create_required().await;
    let store = fixture.store().await;
    let session = session("logical-1", "/workspace/a");
    store.swarm_upsert_session(session.clone()).await.unwrap();
    assert!(matches!(
        store.lock_artifact_session("logical-1", "old").await,
        Err(StoreError::NotFound(_))
    ));
    let guard = store
        .lock_artifact_session("logical-1", &session.root_session_id)
        .await
        .unwrap();
    let locked = sqlx::query(
        "SELECT 1 FROM swarm_sessions WHERE logical_id = 'logical-1' FOR UPDATE NOWAIT",
    )
    .fetch_one(store.pool())
    .await
    .expect_err("workspace read blocks deletion");
    assert_eq!(
        locked
            .as_database_error()
            .and_then(|err| err.code())
            .as_deref(),
        Some("55P03")
    );
    drop(guard);
    let row = crate::domain::ArtifactRow {
        artifact_id: "art_guard".into(),
        logical_id: session.logical_id.clone(),
        name: "test".into(),
        sha256: "a".repeat(64),
        metadata: Default::default(),
        source: "upload".into(),
        created_at: 1,
        expires_at: None,
        idempotency_key: Some("key".into()),
    };
    assert!(matches!(
        store.create_artifact("old", row.clone()).await,
        Err(StoreError::NotFound(_))
    ));
    store
        .create_artifact(&session.root_session_id, row)
        .await
        .unwrap();
    assert!(store
        .get_artifact_by_idempotency("logical-1", "old", "key")
        .await
        .unwrap()
        .is_none());
    assert!(store
        .get_artifact_by_idempotency("logical-1", &session.root_session_id, "key")
        .await
        .unwrap()
        .is_some());
    store.swarm_delete_session("logical-1").await.unwrap();
    store.close().await.unwrap();
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn vault_mutation_and_workspace_read_are_mutually_exclusive() {
    use crate::domain::{
        EnvironmentKind, EnvironmentRef,
        SessionState::{Idle, VaultMutating},
    };
    use crate::store::{ArtifactStore, VaultStore};
    let fixture = TestSchema::create_required().await;
    let store = fixture.store().await;
    let mut row = session("logical-1", "/workspace/a");
    row.environment = EnvironmentRef {
        kind: EnvironmentKind::OpenAiHosted,
        id: Some("env-vault".to_owned()),
    };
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
    // SQLx starts rollback on drop. Wait for that connection to return
    // before checking that the same transition is now admissible.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match store
                .transition_vault_state(&row, &[Idle], VaultMutating)
                .await
            {
                Ok(true) => break,
                Err(crate::vaults::VaultError::Conflict) => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await
                }
                other => panic!("unexpected transition result: {other:?}"),
            }
        }
    })
    .await
    .expect("mutation after reader released");
    assert!(matches!(
        read().await,
        Err(crate::store::StoreError::NotFound(_))
    ));
    assert!(store
        .transition_vault_state(&row, &[VaultMutating], Idle)
        .await
        .unwrap());
    drop(read().await.unwrap());
    store.close().await.unwrap();
    fixture.close().await;
}
