use std::collections::BTreeSet;

use sqlx::{Postgres, Transaction};

use super::{schema_failure, IndexSpec, SwarmStateError};

pub(super) const DDL: &str = include_str!("vault_schema.sql");
pub(super) const INDEX: IndexSpec = IndexSpec {
    name: "swarm_vault_credentials_by_vault",
    table: "swarm_vault_credentials",
    columns: "vault_id, id",
    unique: false,
    partial: false,
    ddl: "CREATE INDEX swarm_vault_credentials_by_vault ON swarm_vault_credentials (vault_id, id)",
};

pub(super) const EXPECTED_COLUMNS: [(&str, &[&str]); 3] = [
    ("swarm_vaults", &["id", "created_at", "name", "metadata"]),
    (
        "swarm_vault_credentials",
        &[
            "id",
            "vault_id",
            "created_at",
            "updated_at",
            "name",
            "metadata",
            "auth_type",
            "secret_name",
            "networking_type",
            "allowed_hosts",
            "secret_revision",
            "crypto_version",
            "key_id",
            "nonce",
            "ciphertext",
        ],
    ),
    (
        "swarm_session_vault_mounts",
        &[
            "logical_id",
            "generation",
            "vault_ids",
            "allowed_domains",
            "crypto_version",
            "key_id",
            "nonce",
            "ciphertext",
        ],
    ),
];

pub(super) async fn refuse_existing_names(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let mut names: Vec<_> = EXPECTED_COLUMNS.iter().map(|(table, _)| *table).collect();
    names.push(INDEX.name);
    let collision: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_class
          WHERE relnamespace = pg_catalog.current_schema()::regnamespace AND relname::text = ANY($1))",
    )
    .bind(names)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v2 names", error))?;
    if collision {
        return Err(SwarmStateError::Schema(
            "v1 schema already contains a reserved v2 Vault relation".into(),
        ));
    }
    Ok(())
}

pub(super) async fn create(tx: &mut Transaction<'_, Postgres>) -> Result<(), SwarmStateError> {
    sqlx::raw_sql(DDL)
        .execute(&mut **tx)
        .await
        .map_err(|error| schema_failure("create Vault schema", error))?;
    Ok(())
}

// PostgreSQL 的 pg_get_constraintdef(..., false) 形式。检查定义而非自动生成的约束名，
// 以拒绝同名但变弱的 CHECK/FK；后续新增约束仍按 subset 检查。
const VAULT_CONSTRAINTS: &[&str] = &[
    "PRIMARY KEY (id)",
    "CHECK ((created_at >= 0))",
    "CHECK (((name IS NULL) OR ((octet_length(name) >= 1) AND (octet_length(name) <= 256))))",
    "CHECK ((jsonb_typeof(metadata) = 'object'::text))",
];
const CREDENTIAL_CONSTRAINTS: &[&str] = &[
    "PRIMARY KEY (id)",
    "FOREIGN KEY (vault_id) REFERENCES swarm_vaults(id) ON DELETE CASCADE",
    "CHECK ((created_at >= 0))",
    "CHECK ((updated_at >= created_at))",
    "CHECK (((octet_length(name) >= 1) AND (octet_length(name) <= 256)))",
    "CHECK ((jsonb_typeof(metadata) = 'object'::text))",
    "CHECK ((auth_type = 'environment_variable'::text))",
    "CHECK ((secret_name ~ '^[A-Za-z_][A-Za-z0-9_]{0,127}$'::text))",
    "CHECK ((networking_type = ANY (ARRAY['limited'::text, 'unrestricted'::text])))",
    "CHECK ((secret_revision >= 1))",
    "CHECK ((crypto_version = 1))",
    "CHECK ((key_id ~ '^[0-9a-f]{32}$'::text))",
    "CHECK ((octet_length(nonce) = 12))",
    "CHECK (((octet_length(ciphertext) >= 17) AND (octet_length(ciphertext) <= 8208)))",
    "CHECK ((array_position(allowed_hosts, NULL::text) IS NULL))",
    "CHECK ((((networking_type = 'limited'::text) AND ((cardinality(allowed_hosts) >= 1) AND (cardinality(allowed_hosts) <= 16))) OR ((networking_type = 'unrestricted'::text) AND (cardinality(allowed_hosts) = 0))))",
];
const MOUNT_CONSTRAINTS: &[&str] = &[
    "PRIMARY KEY (logical_id)",
    "FOREIGN KEY (logical_id) REFERENCES swarm_sessions(logical_id) ON DELETE CASCADE",
    "CHECK ((generation >= 1))",
    "CHECK (((cardinality(vault_ids) <= 16) AND (array_position(vault_ids, NULL::text) IS NULL)))",
    "CHECK (((allowed_domains IS NULL) OR (((cardinality(allowed_domains) >= 1) AND (cardinality(allowed_domains) <= 32)) AND (array_position(allowed_domains, NULL::text) IS NULL))))",
    "CHECK ((((cardinality(vault_ids) = 0) AND (crypto_version IS NULL) AND (key_id IS NULL) AND (nonce IS NULL) AND (ciphertext IS NULL)) OR ((cardinality(vault_ids) > 0) AND (crypto_version IS NOT NULL) AND (crypto_version = 1) AND (key_id IS NOT NULL) AND (key_id ~ '^[0-9a-f]{32}$'::text) AND (nonce IS NOT NULL) AND (octet_length(nonce) = 12) AND (ciphertext IS NOT NULL) AND ((octet_length(ciphertext) >= 17) AND (octet_length(ciphertext) <= 524304)))))",
];

pub(super) async fn verify_constraints(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    for (table, required) in [
        ("swarm_vaults", VAULT_CONSTRAINTS),
        ("swarm_vault_credentials", CREDENTIAL_CONSTRAINTS),
        ("swarm_session_vault_mounts", MOUNT_CONSTRAINTS),
    ] {
        let actual: BTreeSet<String> = sqlx::query_scalar(
            "SELECT pg_catalog.pg_get_constraintdef(c.oid, false)
             FROM pg_catalog.pg_constraint c JOIN pg_catalog.pg_class t ON t.oid = c.conrelid
             WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace AND t.relname = $1
               AND c.contype IN ('p', 'f', 'c') AND c.convalidated AND NOT c.condeferrable",
        )
        .bind(table)
        .fetch_all(&mut **tx)
        .await
        .map_err(|error| schema_failure("verify Vault constraints", error))?
        .into_iter()
        .collect();
        if required.iter().any(|required| !actual.contains(*required)) {
            return Err(SwarmStateError::Schema(format!(
                "missing or invalid Vault constraint on {table}"
            )));
        }
    }
    for (table, columns) in EXPECTED_COLUMNS {
        let nullable: Vec<String> = sqlx::query_scalar(
            "SELECT a.attname::text FROM pg_catalog.pg_attribute a
             JOIN pg_catalog.pg_class t ON t.oid = a.attrelid
             WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace AND t.relname = $1
               AND a.attnum > 0 AND NOT a.attisdropped AND NOT a.attnotnull",
        )
        .bind(table)
        .fetch_all(&mut **tx)
        .await
        .map_err(|error| schema_failure("verify Vault nullability", error))?;
        let optional: &[&str] = match table {
            "swarm_vaults" => &["name"],
            "swarm_session_vault_mounts" => &[
                "allowed_domains",
                "crypto_version",
                "key_id",
                "nonce",
                "ciphertext",
            ],
            _ => &[],
        };
        if nullable.iter().any(|column| {
            columns.contains(&column.as_str()) && !optional.contains(&column.as_str())
        }) {
            return Err(SwarmStateError::Schema(format!(
                "missing Vault NOT NULL constraint on {table}"
            )));
        }
    }
    Ok(())
}
