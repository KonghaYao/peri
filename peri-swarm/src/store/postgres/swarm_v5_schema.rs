//! v5: template object metadata, environment applications and automation
//! template references.
//!
//! The body stays in object storage. Verification pins the catalog shape:
//! column types/defaults/nullability, the named CHECK/FK/PK definitions (after
//! whitespace/parenthesis normalization) and the automation index predicate.

use std::collections::BTreeMap;

use sqlx::{Postgres, Row, Transaction};

use super::{schema_failure, IndexSpec, SwarmStateError};

pub(super) const DDL: &str = include_str!("swarm_v5_schema.sql");

pub(super) const INDEX: IndexSpec = IndexSpec {
    name: "swarm_automations_by_target_template",
    table: "swarm_automations",
    columns: "target_environment_template_id, id",
    unique: false,
    partial: true,
    ddl: "CREATE INDEX swarm_automations_by_target_template
        ON swarm_automations (target_environment_template_id, id)
        WHERE target_environment_template_id IS NOT NULL",
};

pub(super) const EXPECTED_COLUMNS: [(&str, &[&str]); 3] = [
    (
        "swarm_environment_templates",
        &[
            "file_manifest",
            "blob_key",
            "bundle_sha256",
            "bundle_bytes",
            "seed_sha256",
            "network_explicit",
        ],
    ),
    (
        "swarm_environment_applications",
        &[
            "logical_env_id",
            "environment_template_id",
            "seed_sha256",
            "files",
        ],
    ),
    ("swarm_automations", &["target_environment_template_id"]),
];

const TEMPLATE_FK: &str = "swarm_automations_template_fk";
const TEMPLATE_MATCHES_TARGET: &str = "swarm_automations_template_matches_target";
const TEMPLATE_IS_HOSTED: &str = "swarm_automations_template_is_hosted";
const APPLICATION_FK: &str = "swarm_environment_applications_logical_env_id_fkey";
const APPLICATION_PK: &str = "swarm_environment_applications_pkey";

const KEY_SPECS: [(&str, &str, &str, &str); 3] = [
    (
        TEMPLATE_FK,
        "swarm_automations",
        "f",
        "FOREIGN KEY (target_environment_template_id)
         REFERENCES swarm_environment_templates(id) ON DELETE RESTRICT",
    ),
    (
        APPLICATION_FK,
        "swarm_environment_applications",
        "f",
        "FOREIGN KEY (logical_env_id) REFERENCES swarm_bindings(logical_env_id) ON DELETE CASCADE",
    ),
    (
        APPLICATION_PK,
        "swarm_environment_applications",
        "p",
        "PRIMARY KEY (logical_env_id)",
    ),
];

#[derive(Clone, Copy)]
struct ColumnSpec {
    table: &'static str,
    name: &'static str,
    type_name: &'static str,
    not_null: bool,
    default: Option<&'static str>,
    c_collation: bool,
}

const COLUMN_SPECS: [ColumnSpec; 11] = [
    ColumnSpec {
        table: "swarm_environment_templates",
        name: "file_manifest",
        type_name: "jsonb",
        not_null: true,
        default: Some("'[]'::jsonb"),
        c_collation: false,
    },
    ColumnSpec {
        table: "swarm_environment_templates",
        name: "blob_key",
        type_name: "text",
        not_null: true,
        default: Some("''::text"),
        c_collation: false,
    },
    ColumnSpec {
        table: "swarm_environment_templates",
        name: "bundle_sha256",
        type_name: "text",
        not_null: true,
        default: Some("''::text"),
        c_collation: false,
    },
    ColumnSpec {
        table: "swarm_environment_templates",
        name: "bundle_bytes",
        type_name: "bigint",
        not_null: true,
        default: Some("0"),
        c_collation: false,
    },
    ColumnSpec {
        table: "swarm_environment_templates",
        name: "seed_sha256",
        type_name: "text",
        not_null: true,
        default: Some("'808dd94a42f8aec187f2a1f12d3587cf355834afde1f2cdb80c6b5a98d04d04c'::text"),
        c_collation: false,
    },
    ColumnSpec {
        table: "swarm_environment_templates",
        name: "network_explicit",
        type_name: "boolean",
        not_null: true,
        default: Some("false"),
        c_collation: false,
    },
    ColumnSpec {
        table: "swarm_environment_applications",
        name: "logical_env_id",
        type_name: "text",
        not_null: true,
        default: None,
        c_collation: false,
    },
    ColumnSpec {
        table: "swarm_environment_applications",
        name: "environment_template_id",
        type_name: "text",
        not_null: true,
        default: None,
        c_collation: true,
    },
    ColumnSpec {
        table: "swarm_environment_applications",
        name: "seed_sha256",
        type_name: "text",
        not_null: true,
        default: None,
        c_collation: false,
    },
    ColumnSpec {
        table: "swarm_environment_applications",
        name: "files",
        type_name: "jsonb",
        not_null: true,
        default: Some("'[]'::jsonb"),
        c_collation: false,
    },
    ColumnSpec {
        table: "swarm_automations",
        name: "target_environment_template_id",
        type_name: "text",
        not_null: false,
        default: None,
        c_collation: true,
    },
];

struct CheckSpec {
    name: &'static str,
    table: &'static str,
    definition: &'static str,
}

// pg_get_constraintdef(..., true) 省去不影响语义的括号，保留有意义的分组与类型转换。
const BLOB_KEY_CHECK: &str = r#"CHECK (blob_key = ''::text OR bundle_sha256 <> ''::text
    AND octet_length(blob_key) >= 1 AND octet_length(blob_key) <= 512
    AND blob_key ~ '^[a-z0-9][a-z0-9._/-]*$'::text
    AND POSITION(('..'::text) IN (blob_key)) = 0 AND POSITION(('//'::text) IN (blob_key)) = 0
    AND "right"(blob_key, 1) <> '/'::text
    AND "right"(blob_key, 72) = (('/'::text || bundle_sha256) || '.bundle'::text))"#;

const CHECK_SPECS: [CheckSpec; 11] = [
    CheckSpec {
        name: "swarm_templates_file_manifest_shape",
        table: "swarm_environment_templates",
        definition: "CHECK (CASE WHEN jsonb_typeof(file_manifest) = 'array'::text
            THEN jsonb_array_length(file_manifest) <= 50 AND octet_length(file_manifest::text) <= 524288
            ELSE false END)",
    },
    CheckSpec {
        name: "swarm_templates_blob_shape",
        table: "swarm_environment_templates",
        definition: "CHECK (CASE WHEN jsonb_typeof(file_manifest) <> 'array'::text THEN false
            WHEN jsonb_array_length(file_manifest) = 0 THEN blob_key = ''::text
                AND bundle_sha256 = ''::text AND bundle_bytes = 0
            ELSE blob_key <> ''::text AND bundle_sha256 <> ''::text
                AND bundle_bytes >= 1 AND bundle_bytes <= 4399530 END)",
    },
    CheckSpec {
        name: "swarm_templates_bundle_digest",
        table: "swarm_environment_templates",
        definition: "CHECK (bundle_sha256 = ''::text OR bundle_sha256 ~ '^[a-f0-9]{64}$'::text)",
    },
    CheckSpec {
        name: "swarm_templates_seed_digest",
        table: "swarm_environment_templates",
        definition: "CHECK (seed_sha256 ~ '^[a-f0-9]{64}$'::text)",
    },
    CheckSpec {
        name: "swarm_templates_blob_key_shape",
        table: "swarm_environment_templates",
        definition: BLOB_KEY_CHECK,
    },
    CheckSpec {
        name: "swarm_templates_implicit_network_is_default",
        table: "swarm_environment_templates",
        definition: r#"CHECK (network_explicit OR network =
            '{"access": "enabled", "allowed_domains": [], "blocked_domains": []}'::jsonb)"#,
    },
    CheckSpec {
        name: "swarm_env_app_namespace",
        table: "swarm_environment_applications",
        definition: r#"CHECK ("left"(logical_env_id, 8) = 'env_tpl_'::text)"#,
    },
    CheckSpec {
        name: "swarm_env_app_identity",
        table: "swarm_environment_applications",
        definition: "CHECK (octet_length(environment_template_id) >= 1
            AND octet_length(environment_template_id) <= 64 AND seed_sha256 ~ '^[a-f0-9]{64}$'::text)",
    },
    CheckSpec {
        name: "swarm_env_app_files_shape",
        table: "swarm_environment_applications",
        definition: "CHECK (CASE WHEN jsonb_typeof(files) = 'array'::text
            THEN jsonb_array_length(files) <= 50 AND octet_length(files::text) <= 524288
            ELSE false END)",
    },
    CheckSpec {
        name: TEMPLATE_MATCHES_TARGET,
        table: "swarm_automations",
        definition: "CHECK (NOT target_environment_template_id IS DISTINCT FROM
            (target_json #>> '{environment,environment_template_id}'::text[]))",
    },
    CheckSpec {
        name: TEMPLATE_IS_HOSTED,
        table: "swarm_automations",
        definition: "CHECK (target_environment_template_id IS NULL OR COALESCE(
            (target_json ->> 'type'::text) = 'new_session'::text
            AND (target_json #>> '{environment,type}'::text[]) = 'openai_hosted'::text
            AND (target_json #>> '{environment,environment_id}'::text[]) IS NULL, false))",
    },
];

fn constraint_names() -> Vec<&'static str> {
    CHECK_SPECS
        .iter()
        .map(|spec| spec.name)
        .chain(KEY_SPECS.iter().map(|spec| spec.0))
        .collect()
}

pub(super) async fn refuse_existing_names(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let relation: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_class
          WHERE relnamespace = pg_catalog.current_schema()::regnamespace
            AND relname = ANY($1))",
    )
    .bind(
        &[
            "swarm_environment_applications",
            "swarm_automations_by_target_template",
        ][..],
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v5 relations", error))?;
    // 旧 v5 草案的正文列/版本列不是本构建的形状：出现即停止，不静默双写。
    let column: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM pg_catalog.pg_attribute a
            JOIN pg_catalog.pg_class t ON t.oid = a.attrelid
            WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
              AND a.attnum > 0 AND NOT a.attisdropped
              AND ((t.relname = 'swarm_environment_templates' AND a.attname = ANY($1))
                OR (t.relname = 'swarm_automations' AND a.attname = 'target_environment_template_id')))",
    )
    .bind(&[
        "file_manifest",
        "blob_key",
        "bundle_sha256",
        "bundle_bytes",
        "seed_sha256",
        "network_explicit",
        "inline_files",
        "inline_file_manifest",
        "format_version",
    ][..])
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v5 columns", error))?;
    let constraint: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint
          WHERE connamespace = pg_catalog.current_schema()::regnamespace AND conname = ANY($1))",
    )
    .bind(constraint_names())
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v5 constraints", error))?;
    if relation || column || constraint {
        return Err(SwarmStateError::Schema(
            "the existing schema already contains a reserved v5 template/application object".into(),
        ));
    }
    Ok(())
}

pub(super) async fn create(tx: &mut Transaction<'_, Postgres>) -> Result<(), SwarmStateError> {
    sqlx::raw_sql(DDL)
        .execute(&mut **tx)
        .await
        .map_err(|error| schema_failure("create v5 template objects", error))?;
    Ok(())
}

struct ActualColumn {
    type_name: String,
    not_null: bool,
    default: Option<String>,
    collation: String,
}

/// v5 column shape: types, nullability, defaults and the `COLLATE "C"` columns.
pub(super) async fn verify_columns(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let rows = sqlx::query(
        "SELECT t.relname::text AS table_name,
                a.attname::text AS column_name,
                a.atttypid::regtype::text AS type_name,
                a.attnotnull,
                pg_catalog.pg_get_expr(d.adbin, d.adrelid) AS default_expr,
                COALESCE(c.collname, '') AS collation
         FROM pg_catalog.pg_attribute a
         JOIN pg_catalog.pg_class t ON t.oid = a.attrelid
         LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
         LEFT JOIN pg_catalog.pg_collation c ON c.oid = a.attcollation
         WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
           AND a.attnum > 0 AND NOT a.attisdropped
           AND ((t.relname = 'swarm_environment_templates' AND a.attname IN
                    ('file_manifest','blob_key','bundle_sha256','bundle_bytes','seed_sha256',
                     'network_explicit'))
             OR (t.relname = 'swarm_environment_applications' AND a.attname IN
                    ('logical_env_id','environment_template_id','seed_sha256','files'))
             OR (t.relname = 'swarm_automations'
                 AND a.attname = 'target_environment_template_id'))",
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v5 columns", error))?;
    let mut actual: BTreeMap<(String, String), ActualColumn> = BTreeMap::new();
    for row in rows {
        let table: String = row
            .try_get("table_name")
            .map_err(|error| SwarmStateError::Schema(format!("v5 column table: {error}")))?;
        let name: String = row
            .try_get("column_name")
            .map_err(|error| SwarmStateError::Schema(format!("v5 column name: {error}")))?;
        actual.insert(
            (table, name),
            ActualColumn {
                type_name: row
                    .try_get("type_name")
                    .map_err(|error| SwarmStateError::Schema(format!("v5 column type: {error}")))?,
                not_null: row.try_get("attnotnull").map_err(|error| {
                    SwarmStateError::Schema(format!("v5 column nullability: {error}"))
                })?,
                default: row.try_get("default_expr").map_err(|error| {
                    SwarmStateError::Schema(format!("v5 column default: {error}"))
                })?,
                collation: row.try_get("collation").map_err(|error| {
                    SwarmStateError::Schema(format!("v5 column collation: {error}"))
                })?,
            },
        );
    }
    if actual.len() != COLUMN_SPECS.len() {
        return Err(SwarmStateError::Schema(
            "missing or invalid v5 columns".into(),
        ));
    }
    for spec in COLUMN_SPECS {
        let found = actual.get(&(spec.table.to_owned(), spec.name.to_owned()));
        let Some(found) = found else {
            return Err(SwarmStateError::Schema(format!(
                "missing or invalid v5 column: {}.{}",
                spec.table, spec.name
            )));
        };
        let collation_ok = if spec.c_collation {
            found.collation == "C"
        } else {
            found.collation.is_empty() || found.collation == "default"
        };
        if found.type_name != spec.type_name
            || found.not_null != spec.not_null
            || found.default.as_deref() != spec.default
            || !collation_ok
        {
            return Err(SwarmStateError::Schema(format!(
                "missing or invalid v5 column: {}.{}",
                spec.table, spec.name
            )));
        }
    }
    Ok(())
}

struct ActualConstraint {
    kind: String,
    definition: String,
    validated: bool,
    deferrable: bool,
    same_schema_fk: bool,
}

pub(super) async fn verify_constraints(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let rows = sqlx::query(
        "SELECT t.relname::text AS table_name, c.conname::text, c.contype::text,
                pg_catalog.pg_get_constraintdef(c.oid, true) AS definition,
                c.convalidated, c.condeferrable,
                COALESCE(f.relnamespace = t.relnamespace, false) AS same_schema_fk
         FROM pg_catalog.pg_constraint c
         JOIN pg_catalog.pg_class t ON t.oid = c.conrelid
         LEFT JOIN pg_catalog.pg_class f ON f.oid = c.confrelid
         WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
           AND c.conname = ANY($1)",
    )
    .bind(constraint_names())
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v5 constraints", error))?;
    let mut actual: BTreeMap<(String, String), ActualConstraint> = BTreeMap::new();
    for row in rows {
        let table = row
            .try_get("table_name")
            .map_err(|error| SwarmStateError::Schema(format!("v5 constraint table: {error}")))?;
        let name = row
            .try_get("conname")
            .map_err(|error| SwarmStateError::Schema(format!("v5 constraint name: {error}")))?;
        actual.insert(
            (table, name),
            ActualConstraint {
                kind: row.try_get("contype").map_err(|error| {
                    SwarmStateError::Schema(format!("v5 constraint type: {error}"))
                })?,
                definition: row.try_get("definition").map_err(|error| {
                    SwarmStateError::Schema(format!("v5 constraint definition: {error}"))
                })?,
                validated: row.try_get("convalidated").map_err(|error| {
                    SwarmStateError::Schema(format!("v5 constraint validation: {error}"))
                })?,
                deferrable: row.try_get("condeferrable").map_err(|error| {
                    SwarmStateError::Schema(format!("v5 constraint deferrability: {error}"))
                })?,
                same_schema_fk: row.try_get("same_schema_fk").map_err(|error| {
                    SwarmStateError::Schema(format!("v5 constraint target schema: {error}"))
                })?,
            },
        );
    }
    for spec in CHECK_SPECS {
        if !actual
            .get(&(spec.table.to_owned(), spec.name.to_owned()))
            .is_some_and(|found| found.has_shape("c") && check_matches(&spec, &found.definition))
        {
            return Err(invalid_constraint(spec.name));
        }
    }
    for (name, table, kind, expected) in KEY_SPECS {
        if !actual
            .get(&(table.to_owned(), name.to_owned()))
            .is_some_and(|found| {
                found.has_shape(kind)
                    && (kind != "f" || found.same_schema_fk)
                    && normalize_definition(&found.definition) == normalize_definition(expected)
            })
        {
            return Err(invalid_constraint(name));
        }
    }
    Ok(())
}

impl ActualConstraint {
    fn has_shape(&self, kind: &str) -> bool {
        self.kind == kind && self.validated && !self.deferrable
    }
}

fn invalid_constraint(name: &str) -> SwarmStateError {
    SwarmStateError::Schema(format!("missing or invalid v5 constraint: {name}"))
}

/// The automation index must carry the exact predicate, not merely be partial.
pub(super) async fn verify_index_predicate(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let predicate: Option<String> = sqlx::query_scalar(
        "SELECT pg_catalog.pg_get_expr(i.indpred, i.indrelid, true)
         FROM pg_catalog.pg_index i
         JOIN pg_catalog.pg_class idx ON idx.oid = i.indexrelid
         WHERE idx.relnamespace = pg_catalog.current_schema()::regnamespace
           AND idx.relname = $1",
    )
    .bind(INDEX.name)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v5 index predicate", error))?;
    match predicate {
        Some(predicate)
            if normalize_definition(&predicate) == "target_environment_template_id IS NOT NULL" =>
        {
            Ok(())
        }
        _ => Err(SwarmStateError::Schema(format!(
            "missing or invalid index predicate: {}",
            INDEX.name
        ))),
    }
}

/// No DB column may carry template body bytes or the retired inline shape.
pub(super) async fn verify_no_body_columns(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text || '.' || column_name::text
         FROM information_schema.columns
         WHERE table_schema = current_schema()
           AND table_name IN ('swarm_environment_templates', 'swarm_environment_applications')
           AND column_name IN
               ('inline_files','inline_file_manifest','data','body','content','payload',
                'format_version')
         ORDER BY table_name, column_name",
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v5 body columns", error))?;
    if columns.is_empty() {
        Ok(())
    } else {
        Err(SwarmStateError::Schema(format!(
            "template body columns are not owned by this build: {}",
            columns.join(", ")
        )))
    }
}

fn check_matches(spec: &CheckSpec, definition: &str) -> bool {
    let actual = normalize_definition(definition);
    if actual == normalize_definition(spec.definition) {
        return true;
    }
    // POSITION(needle IN haystack) 也可被反解析为 position(haystack, needle)。
    spec.name == "swarm_templates_blob_key_shape"
        && [r#""position""#, "strpos"].into_iter().any(|function| {
            let equivalent = spec
                .definition
                .replace(
                    "POSITION(('..'::text) IN (blob_key))",
                    &format!("{function}(blob_key, '..'::text)"),
                )
                .replace(
                    "POSITION(('//'::text) IN (blob_key))",
                    &format!("{function}(blob_key, '//'::text)"),
                );
            actual == normalize_definition(&equivalent)
        })
}

/// 只归一化引号之外的排版空白，保留 token 边界、分组、cast 与字面量。
fn normalize_definition(sql: &str) -> String {
    let punctuation = |c| matches!(c, '(' | ')' | ',');
    let mut normalized = String::with_capacity(sql.len());
    let mut quoted = None;
    let mut space = false;
    for ch in sql.chars() {
        if let Some(quote) = quoted {
            normalized.push(ch);
            if ch == quote {
                quoted = None;
            }
            continue;
        }
        if ch.is_ascii_whitespace() {
            space = true;
            continue;
        }
        if space && !punctuation(ch) && !normalized.is_empty() && !normalized.ends_with(punctuation)
        {
            normalized.push(' ');
        }
        space = false;
        normalized.push(ch);
        if matches!(ch, '\'' | '"') {
            quoted = Some(ch);
        }
    }
    normalized
}

#[cfg(test)]
#[path = "swarm_v5_schema_test.rs"]
mod tests;
