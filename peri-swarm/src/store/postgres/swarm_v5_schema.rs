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
const APPLICATION_PK: &str = "swarm_environment_applications_pkey";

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
    fragments: &'static [&'static str],
}

const CHECK_SPECS: [CheckSpec; 11] = [
    CheckSpec {
        name: "swarm_templates_file_manifest_shape",
        table: "swarm_environment_templates",
        fragments: &["casewhenjsonb_typeoffile_manifest='array'thenjsonb_array_lengthfile_manifest<=50andoctet_lengthfile_manifest<=524288elsefalseend"],
    },
    CheckSpec {
        name: "swarm_templates_blob_shape",
        table: "swarm_environment_templates",
        fragments: &["casewhenjsonb_typeoffile_manifest<>'array'thenfalsewhenjsonb_array_lengthfile_manifest=0thenblob_key=''andbundle_sha256=''andbundle_bytes=0elseblob_key<>''andbundle_sha256<>''andbundle_bytes>=1andbundle_bytes<=4399530end"],
    },
    CheckSpec {
        name: "swarm_templates_bundle_digest",
        table: "swarm_environment_templates",
        fragments: &["bundle_sha256=''orbundle_sha256~'^[a-f0-9]{64}$'"],
    },
    CheckSpec {
        name: "swarm_templates_seed_digest",
        table: "swarm_environment_templates",
        fragments: &["seed_sha256~'^[a-f0-9]{64}$'"],
    },
    CheckSpec {
        name: "swarm_templates_blob_key_shape",
        table: "swarm_environment_templates",
        fragments: &[
            "blob_key=''orbundle_sha256<>''",
            "octet_lengthblob_key>=1andoctet_lengthblob_key<=512",
            "blob_key~'^[a-z0-9][a-z0-9._/-]*$'",
            "position'..'inblob_key=0",
            "position'//'inblob_key=0",
            "rightblob_key,1<>'/'",
            "rightblob_key,72='/'||bundle_sha256||'.bundle'",
        ],
    },
    CheckSpec {
        name: "swarm_templates_implicit_network_is_default",
        table: "swarm_environment_templates",
        fragments: &["network_explicitornetwork='{\"access\":\"enabled\",\"allowed_domains\":[],\"blocked_domains\":[]}'::jsonb"],
    },
    CheckSpec {
        name: "swarm_env_app_namespace",
        table: "swarm_environment_applications",
        fragments: &["leftlogical_env_id,8='env_tpl_'"],
    },
    CheckSpec {
        name: "swarm_env_app_identity",
        table: "swarm_environment_applications",
        fragments: &[
            "octet_lengthenvironment_template_id>=1andoctet_lengthenvironment_template_id<=64",
            "seed_sha256~'^[a-f0-9]{64}$'",
        ],
    },
    CheckSpec {
        name: "swarm_env_app_files_shape",
        table: "swarm_environment_applications",
        fragments: &["casewhenjsonb_typeoffiles='array'thenjsonb_array_lengthfiles<=50andoctet_lengthfiles<=524288elsefalseend"],
    },
    CheckSpec {
        name: TEMPLATE_MATCHES_TARGET,
        table: "swarm_automations",
        fragments: &["nottarget_environment_template_idisdistinctfromtarget_json#>>'{environment,environment_template_id}'"],
    },
    CheckSpec {
        name: TEMPLATE_IS_HOSTED,
        table: "swarm_automations",
        fragments: &[
            "target_environment_template_idisnullorcoalesce",
            "target_json->>'type'='new_session'",
            "target_json#>>'{environment,type}'='openai_hosted'",
            "target_json#>>'{environment,environment_id}'isnull,false",
        ],
    },
];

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
    .bind(
        &[
            APPLICATION_PK,
            "swarm_templates_file_manifest_shape",
            "swarm_templates_blob_shape",
            "swarm_templates_bundle_digest",
            "swarm_templates_seed_digest",
            "swarm_templates_blob_key_shape",
            "swarm_templates_implicit_network_is_default",
            "swarm_env_app_namespace",
            "swarm_env_app_identity",
            "swarm_env_app_files_shape",
            TEMPLATE_FK,
            TEMPLATE_MATCHES_TARGET,
            TEMPLATE_IS_HOSTED,
        ][..],
    )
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
    table: String,
    kind: String,
    definition: String,
    validated: bool,
    deferrable: bool,
}

pub(super) async fn verify_constraints(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let names: Vec<&str> = CHECK_SPECS
        .iter()
        .map(|spec| spec.name)
        .chain([TEMPLATE_FK, APPLICATION_PK])
        .collect();
    let rows = sqlx::query(
        "SELECT t.relname::text AS table_name, c.conname::text, c.contype::text,
                pg_catalog.pg_get_constraintdef(c.oid, false) AS definition,
                c.convalidated, c.condeferrable
         FROM pg_catalog.pg_constraint c
         JOIN pg_catalog.pg_class t ON t.oid = c.conrelid
         WHERE t.relnamespace = pg_catalog.current_schema()::regnamespace
           AND c.conname = ANY($1)",
    )
    .bind(&names[..])
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| schema_failure("verify v5 constraints", error))?;
    let mut actual: BTreeMap<String, ActualConstraint> = BTreeMap::new();
    for row in rows {
        actual.insert(
            row.try_get("conname")
                .map_err(|error| SwarmStateError::Schema(format!("v5 constraint name: {error}")))?,
            ActualConstraint {
                table: row.try_get("table_name").map_err(|error| {
                    SwarmStateError::Schema(format!("v5 constraint table: {error}"))
                })?,
                kind: row.try_get("contype").map_err(|error| {
                    SwarmStateError::Schema(format!("v5 constraint type: {error}"))
                })?,
                definition: normalize(&row.try_get::<String, _>("definition").map_err(
                    |error| SwarmStateError::Schema(format!("v5 constraint definition: {error}")),
                )?),
                validated: row.try_get("convalidated").map_err(|error| {
                    SwarmStateError::Schema(format!("v5 constraint validation: {error}"))
                })?,
                deferrable: row.try_get("condeferrable").map_err(|error| {
                    SwarmStateError::Schema(format!("v5 constraint deferrability: {error}"))
                })?,
            },
        );
    }
    for spec in CHECK_SPECS {
        let Some(found) = actual.get(spec.name) else {
            return Err(SwarmStateError::Schema(format!(
                "missing or invalid v5 constraint: {}",
                spec.name
            )));
        };
        if found.table != spec.table
            || found.kind != "c"
            || !found.validated
            || found.deferrable
            || spec
                .fragments
                .iter()
                .any(|fragment| !fragment_matches(&found.definition, fragment))
        {
            return Err(SwarmStateError::Schema(format!(
                "missing or invalid v5 constraint: {}",
                spec.name
            )));
        }
    }
    let Some(fk) = actual.get(TEMPLATE_FK) else {
        return Err(SwarmStateError::Schema(format!(
            "missing or invalid v5 constraint: {TEMPLATE_FK}"
        )));
    };
    if fk.table != "swarm_automations"
        || fk.kind != "f"
        || !fk.validated
        || fk.deferrable
        || fk.definition
            != normalize(
                "FOREIGN KEY (target_environment_template_id)
                 REFERENCES swarm_environment_templates(id) ON DELETE RESTRICT",
            )
    {
        return Err(SwarmStateError::Schema(format!(
            "missing or invalid v5 constraint: {TEMPLATE_FK}"
        )));
    }
    let Some(pk) = actual.get(APPLICATION_PK) else {
        return Err(SwarmStateError::Schema(format!(
            "missing or invalid v5 constraint: {APPLICATION_PK}"
        )));
    };
    if pk.table != "swarm_environment_applications"
        || pk.kind != "p"
        || !pk.validated
        || pk.deferrable
        || pk.definition != normalize("PRIMARY KEY (logical_env_id)")
    {
        return Err(SwarmStateError::Schema(format!(
            "missing or invalid v5 constraint: {APPLICATION_PK}"
        )));
    }
    Ok(())
}

/// The automation index must carry the exact predicate, not merely be partial.
pub(super) async fn verify_index_predicate(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), SwarmStateError> {
    let predicate: Option<String> = sqlx::query_scalar(
        "SELECT pg_catalog.pg_get_expr(i.indpred, i.indrelid)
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
        Some(predicate) if normalize(&predicate) == "target_environment_template_idisnotnull" => {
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

/// `POSITION(x IN y)` is parsed as the `position(y, x)` system function, and
/// PostgreSQL has printed both spellings across versions. Accept the two
/// equivalent deparsings; the remaining fragments still pin the expression.
fn fragment_matches(definition: &str, fragment: &str) -> bool {
    definition.contains(fragment)
        || match fragment {
            "position'..'inblob_key=0" => {
                definition.contains("positionblob_key,'..'=0")
                    || definition.contains("position'..',blob_key=0")
                    || definition.contains("strposblob_key,'..'=0")
            }
            "position'//'inblob_key=0" => {
                definition.contains("positionblob_key,'//'=0")
                    || definition.contains("position'//',blob_key=0")
                    || definition.contains("strposblob_key,'//'=0")
            }
            _ => false,
        }
}

/// Lowercase, strip whitespace/parentheses, identifier quotes and text casts.
/// PostgreSQL parenthesizes expressions differently across versions and quotes
/// keyword-named functions; the remaining text still pins every token and
/// operator, so a weakened CHECK is rejected.
fn normalize(sql: &str) -> String {
    let mut normalized = String::with_capacity(sql.len());
    let mut in_literal = false;
    for character in sql.chars() {
        if character == '\'' {
            in_literal = !in_literal;
            normalized.push(character);
            continue;
        }
        if in_literal {
            if !character.is_whitespace() {
                normalized.push(character.to_ascii_lowercase());
            }
            continue;
        }
        if character == '"' || character.is_whitespace() || matches!(character, '(' | ')') {
            continue;
        }
        normalized.push(character.to_ascii_lowercase());
    }
    normalized
        .replace("pg_catalog.", "")
        .replace("::text[]", "")
        .replace("::text", "")
}

#[cfg(test)]
mod tests {
    use super::{fragment_matches, normalize, CHECK_SPECS, TEMPLATE_MATCHES_TARGET};

    fn matches(name: &str, definition: &str) -> bool {
        let spec = CHECK_SPECS
            .iter()
            .find(|spec| spec.name == name)
            .expect("known CHECK spec");
        let definition = normalize(definition);
        spec.fragments
            .iter()
            .all(|fragment| fragment_matches(&definition, fragment))
    }

    #[test]
    fn normalization_removes_formatting_but_not_tokens() {
        assert_eq!(
            normalize("CHECK ((bundle_sha256 = ''::text))"),
            "checkbundle_sha256=''"
        );
        assert_eq!(
            normalize("TARGET_JSON #>> '{environment,type}'"),
            normalize("target_json#>>'{environment,type}'")
        );
        assert_eq!(
            normalize("\"right\"(blob_key, 72)"),
            normalize("right(blob_key,72)")
        );
        assert_eq!(
            normalize("network = '{\"access\": \"enabled\"}'::jsonb"),
            "network='{\"access\":\"enabled\"}'::jsonb"
        );
        assert_ne!(normalize("a = 1 AND b = 2"), normalize("a = 1 OR b = 2"));
        assert_ne!(
            normalize("jsonb_array_length(files) <= 50"),
            normalize("jsonb_array_length(files) <= 51")
        );
    }

    #[test]
    fn between_expectations_follow_the_postgres_deparse_expansion() {
        let blob_shape = "CHECK (
            CASE
                WHEN (jsonb_typeof(file_manifest) <> 'array'::text) THEN false
                WHEN (jsonb_array_length(file_manifest) = 0) THEN
                    ((blob_key = ''::text) AND (bundle_sha256 = ''::text)
                     AND (bundle_bytes = 0))
                ELSE ((blob_key <> ''::text) AND (bundle_sha256 <> ''::text)
                      AND ((bundle_bytes >= 1) AND (bundle_bytes <= 4399530)))
            END)";
        assert!(matches("swarm_templates_blob_shape", blob_shape));

        let blob_key_shape = "CHECK (((blob_key = ''::text) OR (
            (bundle_sha256 <> ''::text)
            AND (octet_length(blob_key) >= 1) AND (octet_length(blob_key) <= 512)
            AND (blob_key ~ '^[a-z0-9][a-z0-9._/-]*$'::text)
            AND (POSITION(('..'::text) IN (blob_key)) = 0)
            AND (POSITION(('//'::text) IN (blob_key)) = 0)
            AND (\"right\"(blob_key, 1) <> '/'::text)
            AND (\"right\"(blob_key, 72) = (('/'::text || bundle_sha256) || '.bundle'::text))
        )))";
        assert!(matches("swarm_templates_blob_key_shape", blob_key_shape));

        let application_identity = "CHECK (((octet_length(environment_template_id) >= 1)
            AND (octet_length(environment_template_id) <= 64)
            AND (seed_sha256 ~ '^[a-f0-9]{64}$'::text)))";
        assert!(matches("swarm_env_app_identity", application_identity));
    }

    #[test]
    fn not_distinct_from_is_matched_in_its_reverse_deparse() {
        let actual = "CHECK ((NOT (target_environment_template_id IS DISTINCT FROM
            (target_json #>> '{environment,environment_template_id}'::text[]))))";
        assert!(matches(TEMPLATE_MATCHES_TARGET, actual));
    }

    #[test]
    fn no_check_fragment_relies_on_between_deparse() {
        for spec in CHECK_SPECS {
            for fragment in spec.fragments {
                assert!(
                    !fragment.contains("between"),
                    "{} must use the >=/<= expansion PostgreSQL prints",
                    spec.name
                );
            }
        }
    }
}
