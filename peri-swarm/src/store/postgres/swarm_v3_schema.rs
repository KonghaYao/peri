//! v3 Objects: Agents, environment templates, Automations and invocations.
//!
//! Mirrors [`super::vault_schema`]: the DDL is one owned file, the reserved
//! names are refused before it runs, and verification checks the catalog
//! (columns, index definitions, `pg_get_constraintdef` text and NOT NULL) rather
//! than trusting the DDL string. A same-named weaker constraint is rejected.

use std::collections::BTreeSet;

use sqlx::{Postgres, Transaction};

use super::{schema_failure, IndexSpec, SwarmStateError};

pub(super) const DDL: &str = include_str!("swarm_v3_schema.sql");

pub(super) const INDEXES: [IndexSpec; 5] = [
    IndexSpec {
        name: "swarm_automations_due",
        table: "swarm_automations",
        columns: "next_run_at, id",
        unique: false,
        partial: true,
        ddl: "CREATE INDEX swarm_automations_due ON swarm_automations (next_run_at, id)
            WHERE status = 'active' AND next_run_at IS NOT NULL",
    },
    IndexSpec {
        name: "swarm_automations_by_target_session",
        table: "swarm_automations",
        columns: "target_session_id, id",
        unique: false,
        partial: true,
        ddl: "CREATE INDEX swarm_automations_by_target_session ON swarm_automations (target_session_id, id)
            WHERE target_session_id IS NOT NULL",
    },
    IndexSpec {
        name: "swarm_automations_by_target_agent",
        table: "swarm_automations",
        columns: "target_agent_id, id",
        unique: false,
        partial: true,
        ddl: "CREATE INDEX swarm_automations_by_target_agent ON swarm_automations (target_agent_id, id)
            WHERE target_agent_id IS NOT NULL",
    },
    IndexSpec {
        name: "swarm_automation_invocations_occurrence",
        table: "swarm_automation_invocations",
        columns: "automation_id, scheduled_at",
        unique: true,
        partial: true,
        ddl: "CREATE UNIQUE INDEX swarm_automation_invocations_occurrence
            ON swarm_automation_invocations (automation_id, scheduled_at)
            WHERE scheduled_at IS NOT NULL",
    },
    IndexSpec {
        name: "swarm_automation_invocations_queue",
        table: "swarm_automation_invocations",
        columns: "created_at, id",
        unique: false,
        partial: true,
        ddl: "CREATE INDEX swarm_automation_invocations_queue
            ON swarm_automation_invocations (created_at, id)
            WHERE status = 'queued'",
    },
];

pub(super) const EXPECTED_COLUMNS: [(&str, &[&str]); 4] = [
    (
        "swarm_agents",
        &[
            "id",
            "created_at",
            "updated_at",
            "name",
            "model",
            "instructions",
            "metadata",
            "multi_agent",
            "reasoning",
            "service_tier",
            "text",
            "tools",
            "compaction",
            "experimental",
        ],
    ),
    (
        "swarm_environment_templates",
        &[
            "id",
            "created_at",
            "updated_at",
            "name",
            "capability_directories",
            "desktop",
            "network",
            "packages",
            "skills",
        ],
    ),
    (
        "swarm_automations",
        &[
            "id",
            "created_at",
            "name",
            "type",
            "status",
            "pause_reason",
            "created_by",
            "metadata",
            "expression",
            "timezone",
            "run_at",
            "next_run_at",
            "target_json",
            "target_agent_id",
            "target_session_id",
        ],
    ),
    (
        "swarm_automation_invocations",
        &[
            "automation_id",
            "id",
            "created_at",
            "scheduled_at",
            "status",
            "source_json",
            "session_id",
            "error_json",
            "skip_reason",
            "claimed_by",
            "lease_expires_at",
            "attempts",
            "finished_at",
        ],
    ),
];

pub(super) async fn refuse_existing_names(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let mut names: Vec<&str> = EXPECTED_COLUMNS.iter().map(|(table, _)| *table).collect();
    names.extend(INDEXES.iter().map(|index| index.name));
    let collision: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_class
          WHERE relnamespace = pg_catalog.current_schema()::regnamespace AND relname::text = ANY($1))",
    )
    .bind(names)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v3 names", error))?;
    if collision {
        return Err(SwarmStateError::Schema(
            "the existing schema already contains a reserved v3 Agents relation".into(),
        ));
    }
    Ok(())
}

pub(super) async fn create(tx: &mut Transaction<'_, Postgres>) -> Result<(), SwarmStateError> {
    sqlx::raw_sql(DDL)
        .execute(&mut **tx)
        .await
        .map_err(|error| schema_failure("create v3 Agents schema", error))?;
    Ok(())
}

// PostgreSQL 的 pg_get_constraintdef(..., false) 形式。检查定义而非自动生成的约束名，
// 以拒绝同名但变弱的 CHECK/FK；后续新增约束仍按 subset 检查。
const AGENT_CONSTRAINTS: &[&str] = &[
    "PRIMARY KEY (id)",
    "CHECK ((created_at >= 0))",
    "CHECK ((updated_at >= created_at))",
    "CHECK (((name IS NULL) OR ((octet_length(name) >= 1) AND (octet_length(name) <= 256))))",
    "CHECK (((octet_length(model) >= 1) AND (octet_length(model) <= 256)))",
    "CHECK (((instructions IS NULL) OR (octet_length(instructions) <= 65536)))",
    "CHECK ((jsonb_typeof(metadata) = 'object'::text))",
    "CHECK ((jsonb_typeof(multi_agent) = 'object'::text))",
    "CHECK ((jsonb_typeof(reasoning) = 'object'::text))",
    "CHECK ((service_tier = ANY (ARRAY['auto'::text, 'default'::text, 'flex'::text, 'priority'::text, 'fast'::text, 'ultrafast'::text])))",
    "CHECK ((jsonb_typeof(text) = 'object'::text))",
    "CHECK (((jsonb_typeof(tools) = 'array'::text) AND (pg_column_size(tools) <= 4194304)))",
    "CHECK ((jsonb_typeof(compaction) = 'object'::text))",
    "CHECK ((jsonb_typeof(experimental) = 'object'::text))",
];
const TEMPLATE_CONSTRAINTS: &[&str] = &[
    "PRIMARY KEY (id)",
    "CHECK ((created_at >= 0))",
    "CHECK ((updated_at >= created_at))",
    "CHECK (((name IS NULL) OR ((octet_length(name) >= 1) AND (octet_length(name) <= 256))))",
    "CHECK ((jsonb_typeof(capability_directories) = 'array'::text))",
    "CHECK (((desktop IS NULL) OR (jsonb_typeof(desktop) = 'object'::text)))",
    "CHECK ((jsonb_typeof(network) = 'object'::text))",
    "CHECK ((jsonb_typeof(packages) = 'object'::text))",
    "CHECK ((jsonb_typeof(skills) = 'array'::text))",
];
const AUTOMATION_CONSTRAINTS: &[&str] = &[
    "PRIMARY KEY (id)",
    "FOREIGN KEY (target_agent_id) REFERENCES swarm_agents(id) ON DELETE RESTRICT",
    "CHECK ((created_at >= 0))",
    "CHECK (((octet_length(name) >= 1) AND (octet_length(name) <= 256)))",
    "CHECK ((type = ANY (ARRAY['once'::text, 'periodic'::text])))",
    "CHECK ((status = ANY (ARRAY['active'::text, 'paused'::text, 'completed'::text])))",
    "CHECK (((pause_reason IS NULL) OR (pause_reason = 'target_session_failed'::text)))",
    "CHECK (((jsonb_typeof(created_by) = 'object'::text) AND ((created_by ->> 'type'::text) = ANY (ARRAY['developer'::text, 'agent'::text]))))",
    "CHECK ((jsonb_typeof(metadata) = 'object'::text))",
    "CHECK (((run_at IS NULL) OR (run_at >= 0)))",
    "CHECK (((next_run_at IS NULL) OR (next_run_at >= 0)))",
    "CHECK (((jsonb_typeof(target_json) = 'object'::text) AND ((target_json ->> 'type'::text) = ANY (ARRAY['new_session'::text, 'existing_session'::text]))))",
    "CHECK ((((type = 'periodic'::text) AND (expression IS NOT NULL) AND (timezone IS NOT NULL) AND (run_at IS NULL)) OR ((type = 'once'::text) AND (run_at IS NOT NULL) AND (expression IS NULL) AND (timezone IS NULL))))",
    "CHECK ((((status = 'active'::text) AND (next_run_at IS NOT NULL)) OR ((status = ANY (ARRAY['paused'::text, 'completed'::text])) AND (next_run_at IS NULL))))",
    "CHECK (((type = 'once'::text) OR (status <> 'completed'::text)))",
    "CHECK (((pause_reason IS NULL) OR (status = 'paused'::text)))",
    "CHECK ((NOT (target_agent_id IS DISTINCT FROM (target_json ->> 'agent_id'::text))))",
    "CHECK ((NOT (target_session_id IS DISTINCT FROM (target_json ->> 'session_id'::text))))",
];
const INVOCATION_CONSTRAINTS: &[&str] = &[
    "PRIMARY KEY (automation_id, id)",
    "FOREIGN KEY (automation_id) REFERENCES swarm_automations(id) ON DELETE CASCADE",
    "CHECK ((created_at >= 0))",
    "CHECK (((scheduled_at IS NULL) OR (scheduled_at >= 0)))",
    "CHECK ((status = ANY (ARRAY['queued'::text, 'completed'::text, 'failed'::text, 'skipped'::text])))",
    "CHECK ((jsonb_typeof(source_json) = 'object'::text))",
    "CHECK (((error_json IS NULL) OR (jsonb_typeof(error_json) = 'object'::text)))",
    "CHECK (((skip_reason IS NULL) OR (skip_reason = 'pending_delivery'::text)))",
    "CHECK ((attempts >= 0))",
    "CHECK (((claimed_by IS NULL) = (lease_expires_at IS NULL)))",
    "CHECK (((status = 'queued'::text) OR ((claimed_by IS NULL) AND (lease_expires_at IS NULL))))",
    "CHECK (((skip_reason IS NULL) OR (status = 'skipped'::text)))",
    "CHECK (((error_json IS NULL) OR (status = 'failed'::text)))",
];

const OPTIONAL_COLUMNS: [(&str, &[&str]); 4] = [
    ("swarm_agents", &["name", "instructions"]),
    ("swarm_environment_templates", &["name", "desktop"]),
    (
        "swarm_automations",
        &[
            "pause_reason",
            "expression",
            "timezone",
            "run_at",
            "next_run_at",
            "target_agent_id",
            "target_session_id",
            // v5 adds this nullable D3 reservation; v5 verifies its exact
            // nullability, FK, CHECKs and partial index. v3 keeps rejecting any
            // other nullable column.
            "target_environment_template_id",
        ],
    ),
    (
        "swarm_automation_invocations",
        &[
            "scheduled_at",
            "session_id",
            "error_json",
            "skip_reason",
            "claimed_by",
            "lease_expires_at",
            "finished_at",
        ],
    ),
];

fn first_unexpected_nullable<'a>(allowed: &[&str], nullable: &'a [String]) -> Option<&'a str> {
    nullable
        .iter()
        .find(|column| !allowed.contains(&column.as_str()))
        .map(String::as_str)
}

pub(super) async fn verify_constraints(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    for (table, required) in [
        ("swarm_agents", AGENT_CONSTRAINTS),
        ("swarm_environment_templates", TEMPLATE_CONSTRAINTS),
        ("swarm_automations", AUTOMATION_CONSTRAINTS),
        ("swarm_automation_invocations", INVOCATION_CONSTRAINTS),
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
        .map_err(|error| schema_failure("verify v3 constraints", error))?
        .into_iter()
        .collect();
        if required.iter().any(|required| !actual.contains(*required)) {
            return Err(SwarmStateError::Schema(format!(
                "missing or invalid v3 constraint on {table}"
            )));
        }
    }
    for (table, optional) in OPTIONAL_COLUMNS {
        let nullable: Vec<String> = sqlx::query_scalar(
            "SELECT a.attname::text FROM pg_catalog.pg_attribute a
             JOIN pg_catalog.pg_class t ON t.oid = a.attrelid
             WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace AND t.relname = $1
               AND a.attnum > 0 AND NOT a.attisdropped AND NOT a.attnotnull",
        )
        .bind(table)
        .fetch_all(&mut **tx)
        .await
        .map_err(|error| schema_failure("verify v3 nullability", error))?;
        if first_unexpected_nullable(optional, &nullable).is_some() {
            return Err(SwarmStateError::Schema(format!(
                "missing v3 NOT NULL constraint on {table}"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{first_unexpected_nullable, OPTIONAL_COLUMNS};

    fn automation_allowlist() -> &'static [&'static str] {
        OPTIONAL_COLUMNS
            .iter()
            .find(|(table, _)| *table == "swarm_automations")
            .expect("automation allowlist")
            .1
    }

    #[test]
    fn the_v5_template_reference_is_the_only_added_nullable_column() {
        let nullable = vec![
            "target_agent_id".to_owned(),
            "target_environment_template_id".to_owned(),
        ];
        assert_eq!(
            first_unexpected_nullable(automation_allowlist(), &nullable),
            None
        );
    }

    #[test]
    fn an_unknown_nullable_column_is_still_rejected() {
        let nullable = vec![
            "target_environment_template_id".to_owned(),
            "unexpected_nullable".to_owned(),
        ];
        assert_eq!(
            first_unexpected_nullable(automation_allowlist(), &nullable),
            Some("unexpected_nullable")
        );
    }
}
