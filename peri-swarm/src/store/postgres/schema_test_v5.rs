//! v5 template/application migration (real PostgreSQL, `#[ignore]`d).
//!
//! Run with an isolated DSN:
//! `cargo test -p peri-swarm --lib -- --ignored store::postgres::schema::tests::v5`

use super::super::{
    create_v1_schema, swarm_v3_schema, swarm_v4_schema, vault_schema, PIN_VERSION_SQL,
    SWARM_STATE_CONTRACT, SWARM_STATE_ENGINE,
};
use super::migration::LEGACY_CREATED_AT;
use crate::domain::{
    TemplateArtifact, TemplateDefinition, TemplateManifestEntry, TemplateNetwork, TemplateRow,
};
use crate::store::postgres::test_fixture::TestSchema;
use crate::store::{SwarmStateStore, TemplateStore};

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

async fn scalar<T>(fixture: &TestSchema, sql: &'static str) -> T
where
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
{
    let pool = fixture.pool().await;
    let value = sqlx::query_scalar(sql).fetch_one(&pool).await.expect(sql);
    pool.close().await;
    value
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn fresh_v5_owns_fourteen_tables_and_the_full_constraint_shape() {
    let fixture = TestSchema::create_required().await;
    let store = fixture.store().await;
    assert_eq!(
        fixture.meta().await,
        [(5, SWARM_STATE_ENGINE.into(), SWARM_STATE_CONTRACT.into())]
    );
    let tables = fixture
        .relations()
        .await
        .into_iter()
        .filter(|(kind, _)| kind == "r" || kind == "p")
        .count();
    assert_eq!(tables, 14, "13 v4 tables plus the application table");

    let application: bool = scalar(
        &fixture,
        "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_class
          WHERE relnamespace = current_schema()::regnamespace
            AND relname = 'swarm_environment_applications' AND relkind = 'r')",
    )
    .await;
    assert!(application);
    let nullable: bool = scalar(
        &fixture,
        "SELECT NOT a.attnotnull FROM pg_catalog.pg_attribute a
         JOIN pg_catalog.pg_class t ON t.oid = a.attrelid
         WHERE t.relnamespace = current_schema()::regnamespace
           AND t.relname = 'swarm_automations'
           AND a.attname = 'target_environment_template_id'
           AND a.attnum > 0 AND NOT a.attisdropped",
    )
    .await;
    assert!(nullable, "D1 reserves the D3 reference as nullable");
    let fk_target: bool = scalar(
        &fixture,
        "SELECT confrelid = 'swarm_environment_templates'::regclass
         FROM pg_catalog.pg_constraint
         WHERE connamespace = current_schema()::regnamespace
           AND conname = 'swarm_automations_template_fk' AND contype = 'f'",
    )
    .await;
    assert!(fk_target);
    let predicate: String = scalar(
        &fixture,
        "SELECT pg_catalog.pg_get_expr(i.indpred, i.indrelid)
         FROM pg_catalog.pg_index i
         JOIN pg_catalog.pg_class idx ON idx.oid = i.indexrelid
         WHERE idx.relnamespace = current_schema()::regnamespace
           AND idx.relname = 'swarm_automations_by_target_template'",
    )
    .await;
    assert!(
        predicate.contains("target_environment_template_id IS NOT NULL"),
        "the index must be partial on the template reference: {predicate}"
    );
    let application_fk_target: bool = scalar(
        &fixture,
        "SELECT confrelid = 'swarm_bindings'::regclass
         FROM pg_catalog.pg_constraint
         WHERE connamespace = current_schema()::regnamespace
           AND conname = 'swarm_environment_applications_logical_env_id_fkey'",
    )
    .await;
    assert!(
        application_fk_target,
        "the application FK targets swarm_bindings"
    );
    let application_fk_delete: String = scalar(
        &fixture,
        "SELECT confdeltype::text
         FROM pg_catalog.pg_constraint
         WHERE connamespace = current_schema()::regnamespace
           AND conname = 'swarm_environment_applications_logical_env_id_fkey'",
    )
    .await;
    assert_eq!(
        application_fk_delete, "c",
        "the application FK cascades on delete"
    );
    let body_columns: i64 = scalar(
        &fixture,
        "SELECT count(*) FROM information_schema.columns
         WHERE table_schema = current_schema()
           AND table_name IN ('swarm_environment_templates', 'swarm_environment_applications')
           AND column_name IN
               ('inline_files','inline_file_manifest','data','body','content','payload',
                'format_version')",
    )
    .await;
    assert_eq!(body_columns, 0);
    let checks: i64 = scalar(
        &fixture,
        "SELECT count(*) FROM pg_catalog.pg_constraint
         WHERE connamespace = current_schema()::regnamespace AND contype = 'c'
           AND convalidated AND NOT condeferrable
           AND conname IN (
             'swarm_templates_file_manifest_shape', 'swarm_templates_blob_shape',
             'swarm_templates_bundle_digest', 'swarm_templates_seed_digest',
             'swarm_templates_blob_key_shape', 'swarm_templates_implicit_network_is_default',
             'swarm_env_app_namespace', 'swarm_env_app_identity', 'swarm_env_app_files_shape',
             'swarm_automations_template_matches_target', 'swarm_automations_template_is_hosted')",
    )
    .await;
    assert_eq!(checks, 11);
    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn application_fk_drift_is_refused() {
    let fixture = TestSchema::create_required().await;
    fixture.store().await.close().await.expect("install v5");
    let name = "swarm_environment_applications_logical_env_id_fkey";
    fixture
        .execute(&format!(
            "ALTER TABLE swarm_environment_applications DROP CONSTRAINT {name}"
        ))
        .await;
    assert_invalid_constraint(&fixture, name).await;

    fixture
        .execute(&format!(
            "ALTER TABLE swarm_environment_applications ADD CONSTRAINT {name}
             FOREIGN KEY (logical_env_id) REFERENCES swarm_bindings(logical_env_id) ON DELETE RESTRICT"
        ))
        .await;
    assert_invalid_constraint(&fixture, name).await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn weakened_application_check_is_refused() {
    let fixture = TestSchema::create_required().await;
    fixture.store().await.close().await.expect("install v5");
    let name = "swarm_env_app_namespace";
    fixture
        .execute(&format!(
            "ALTER TABLE swarm_environment_applications DROP CONSTRAINT {name},
             ADD CONSTRAINT {name} CHECK (left(logical_env_id, 8) = 'env_tpl_' OR logical_env_id <> '')"
        ))
        .await;
    assert_invalid_constraint(&fixture, name).await;
}

async fn assert_invalid_constraint(fixture: &TestSchema, name: &str) {
    let error = SwarmStateStore::open(&fixture.config())
        .await
        .expect_err("schema drift must fail closed");
    assert!(
        matches!(error, crate::store::SwarmStateError::Schema(ref detail)
        if detail == &format!("missing or invalid v5 constraint: {name}"))
    );
    let pool = fixture.pool().await;
    let mut tx = pool.begin().await.unwrap();
    let error = super::super::require_current_schema(&mut tx)
        .await
        .expect_err("read-only verifier must also reject schema drift");
    assert!(
        matches!(error, crate::store::SwarmStateError::Schema(ref detail)
        if detail == &format!("missing or invalid v5 constraint: {name}"))
    );
    tx.rollback().await.unwrap();
    pool.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn v4_rows_gain_empty_artifacts_and_keep_explicit_network_rows_readable() {
    let fixture = TestSchema::create_required().await;
    install_v4(&fixture).await;
    let pool = fixture.pool().await;
    sqlx::query(
        "INSERT INTO swarm_environment_templates
            (id, created_at, updated_at, network, packages)
         VALUES ('tmpl_legacy', 7, 8,
            '{\"access\":\"restricted\",\"allowed_domains\":[\"example.test\"],\"blocked_domains\":[]}',
            '{\"npm\":[],\"python\":[],\"system\":[]}')",
    )
    .execute(&pool)
    .await
    .expect("legacy template");
    pool.close().await;

    let store = fixture.store().await;
    let row = store
        .get_template("tmpl_legacy")
        .await
        .expect("read migrated template")
        .expect("row");
    assert_eq!(row.artifact, TemplateArtifact::empty());
    assert!(
        row.network_explicit,
        "existing rows were explicit by default"
    );
    assert_eq!(row.created_at, 7);
    assert_eq!(row.updated_at, 8);
    assert_eq!(fixture.meta().await[0].0, 5);
    let pool = fixture.pool().await;
    let defaults: (String, String, String, i64, String, bool) = sqlx::query_as(
        "SELECT blob_key, bundle_sha256, seed_sha256, bundle_bytes, file_manifest::text,
                network_explicit
         FROM swarm_environment_templates WHERE id = 'tmpl_legacy'",
    )
    .fetch_one(&pool)
    .await
    .expect("v5 defaults");
    pool.close().await;
    assert_eq!(defaults.0, "");
    assert_eq!(defaults.1, "");
    assert_eq!(
        defaults.2,
        crate::domain::template_bundle::EMPTY_SEED_SHA256
    );
    assert_eq!(defaults.3, 0);
    assert_eq!(defaults.4, "[]");
    assert!(defaults.5);
    store.close().await.expect("close");
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn implicit_non_default_network_is_rejected_by_the_check() {
    let fixture = TestSchema::create_required().await;
    fixture.store().await.close().await.expect("install v5");
    let pool = fixture.pool().await;
    let error = sqlx::query(
        "INSERT INTO swarm_environment_templates
            (id, created_at, updated_at, network, packages, network_explicit)
         VALUES ('tmpl_bad', 1, 1,
            '{\"access\":\"disabled\",\"allowed_domains\":[],\"blocked_domains\":[]}',
            '{\"npm\":[],\"python\":[],\"system\":[]}', FALSE)",
    )
    .execute(&pool)
    .await
    .expect_err("implicit non-default network must violate the CHECK");
    pool.close().await;
    assert!(
        error
            .to_string()
            .contains("swarm_templates_implicit_network_is_default"),
        "{error}"
    );
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn an_unknown_nullable_column_is_still_rejected_by_the_v3_verifier() {
    let fixture = TestSchema::create_required().await;
    fixture.store().await.close().await.expect("install v5");
    fixture
        .execute("ALTER TABLE swarm_agents ADD COLUMN future_note TEXT")
        .await;
    let error = SwarmStateStore::open(&fixture.config())
        .await
        .expect_err("an unlisted nullable column must fail closed");
    assert!(
        matches!(error, crate::store::SwarmStateError::Schema(ref detail)
            if detail.contains("missing v3 NOT NULL constraint on swarm_agents")),
        "{error:?}"
    );
    fixture.close().await;
}

#[tokio::test]
#[ignore = "requires PERI_TEST_POSTGRES_URL"]
async fn template_store_round_trips_manifest_metadata_and_network_explicit() {
    let fixture = TestSchema::create_required().await;
    let store = fixture.store().await;
    let digest = "a".repeat(64);
    let seed = "b".repeat(64);
    let mut row = TemplateRow::new(
        "tmpl_v5_round_trip".into(),
        1,
        1,
        TemplateDefinition {
            network: TemplateNetwork {
                access: crate::domain::NetworkAccess::Restricted,
                allowed_domains: vec!["example.test".into()],
                blocked_domains: Vec::new(),
            },
            ..TemplateDefinition::default()
        },
    );
    row.artifact = TemplateArtifact {
        manifest: vec![TemplateManifestEntry {
            path: "/workspace/a.txt".into(),
            size_bytes: 5,
            sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".into(),
        }],
        blob_key: format!("peri-swarm/templates/v1/tmpl_v5_round_trip/{digest}.bundle"),
        bundle_sha256: digest,
        bundle_bytes: 55,
        seed_sha256: seed,
    };
    row.validate().expect("valid metadata");
    store.create_template(row.clone()).await.expect("create");
    assert_eq!(
        store.get_template(&row.id).await.expect("get").unwrap(),
        row
    );

    let kept = store
        .update_template(
            &row.id,
            crate::domain::TemplatePatch {
                name: crate::domain::UpdateField::Set("kept".into()),
                updated_at: 2,
                ..crate::domain::TemplatePatch::default()
            },
        )
        .await
        .expect("Keep network");
    assert!(kept.network_explicit);
    assert_eq!(kept.artifact, row.artifact);

    let implicit = store
        .update_template(
            &row.id,
            crate::domain::TemplatePatch {
                network: crate::domain::UpdateField::Set(TemplateNetwork::default()),
                updated_at: 3,
                ..crate::domain::TemplatePatch::default()
            },
        )
        .await
        .expect("Set default network");
    assert!(!implicit.network_explicit);
    assert_eq!(implicit.artifact, row.artifact);
    store.close().await.expect("close");
    fixture.close().await;
}
