//! PostgreSQL half of [`TemplateStore`].
//!
//! 嵌套元数据用 JSONB；正文只经过对象端口，不进入 SQL 参数。

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::types::Json;
use sqlx::Row;

use super::budget::{
    is_foreign_key_violation, unexplained, unreadable, within_batch, within_budget_mapped,
    REQUEST_BUDGET,
};
use super::SwarmStateStore;
use crate::domain::{
    ResourceWindow, TemplateArtifact, TemplateDefinition, TemplateDesktop, TemplateNetwork,
    TemplatePackages, TemplatePatch, TemplateRow, TemplateSkill,
};
use crate::objects::TemplateObjectStore;
use crate::store::{StoreError, TemplateReplacement, TemplateStore};

const INSERT_TEMPLATE_SQL: &str =
    "INSERT INTO swarm_environment_templates (id, created_at, updated_at, name,
        capability_directories, desktop, network, packages, skills, file_manifest, blob_key,
        bundle_sha256, bundle_bytes, seed_sha256, network_explicit)
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)";
const SELECT_TEMPLATE_SQL: &str = "SELECT id, created_at, updated_at, name, capability_directories,
        desktop, network, packages, skills, file_manifest, blob_key, bundle_sha256, bundle_bytes,
        seed_sha256, network_explicit
     FROM swarm_environment_templates WHERE id = $1";
const LOCK_TEMPLATE_SQL: &str = "SELECT id, created_at, updated_at, name, capability_directories,
        desktop, network, packages, skills, file_manifest, blob_key, bundle_sha256, bundle_bytes,
        seed_sha256, network_explicit
     FROM swarm_environment_templates WHERE id = $1 FOR UPDATE";
const UPDATE_TEMPLATE_SQL: &str = "UPDATE swarm_environment_templates SET updated_at = $2,
        name = $3, capability_directories = $4, desktop = $5, network = $6, packages = $7,
        skills = $8, network_explicit = $9, file_manifest = $10, blob_key = $11,
        bundle_sha256 = $12, bundle_bytes = $13, seed_sha256 = $14
     WHERE id = $1";
const LOCK_BLOB_KEY_SQL: &str =
    "SELECT blob_key FROM swarm_environment_templates WHERE id = $1 FOR UPDATE";
const DELETE_TEMPLATE_SQL: &str =
    "DELETE FROM swarm_environment_templates WHERE id = $1 RETURNING blob_key";
fn db_error(error: &sqlx::Error) -> StoreError {
    if let Some(db) = error.as_database_error() {
        if db.is_unique_violation() {
            return StoreError::Conflict("template identity conflict".into());
        }
        if is_foreign_key_violation(error)
            && db.constraint() == Some("swarm_automations_template_fk")
        {
            return StoreError::InUse {
                resource: "automation",
                first_id: None,
                count: 1,
            };
        }
    }
    StoreError::Unavailable("template database operation failed".into())
}

const LIST_TEMPLATES_SQL: &str = "SELECT id, created_at, updated_at, name, capability_directories,
        desktop, network, packages, skills, file_manifest, blob_key, bundle_sha256, bundle_bytes,
        seed_sha256, network_explicit
     FROM swarm_environment_templates
     WHERE ($1 = '' OR CASE WHEN $2 THEN id > $1 ELSE id < $1 END)
     ORDER BY CASE WHEN $2 THEN id END ASC, CASE WHEN NOT $2 THEN id END DESC LIMIT $3";

fn json_value<T: Serialize>(value: &T, field: &'static str) -> Result<Value, StoreError> {
    serde_json::to_value(value).map_err(|error| {
        StoreError::Unavailable(format!(
            "cannot encode environment template {field}: {error}"
        ))
    })
}

fn decode_json<T: DeserializeOwned>(row: &PgRow, field: &'static str) -> Result<T, StoreError> {
    row.try_get::<Json<T>, _>(field)
        .map(|Json(value)| value)
        .map_err(|error| unreadable(format!("environment template {field}: {error}")))
}

fn decode_optional_json<T: DeserializeOwned>(
    row: &PgRow,
    field: &'static str,
) -> Result<Option<T>, StoreError> {
    row.try_get::<Option<Json<T>>, _>(field)
        .map(|value| value.map(|Json(value)| value))
        .map_err(|error| unreadable(format!("environment template {field}: {error}")))
}

fn decode_template(row: &PgRow) -> Result<TemplateRow, StoreError> {
    let definition = TemplateDefinition {
        name: row
            .try_get("name")
            .map_err(|error| unreadable(format!("environment template name: {error}")))?,
        capability_directories: decode_json(row, "capability_directories")?,
        desktop: decode_optional_json::<TemplateDesktop>(row, "desktop")?,
        network: decode_json::<TemplateNetwork>(row, "network")?,
        packages: decode_json::<TemplatePackages>(row, "packages")?,
        skills: decode_json::<Vec<TemplateSkill>>(row, "skills")?,
    };
    let corrupt = |_| crate::objects::TemplateObjectError::Corrupt;
    let size: i64 = row.try_get("bundle_bytes").map_err(corrupt)?;
    let artifact = TemplateArtifact {
        manifest: decode_json(row, "file_manifest")
            .map_err(|_| crate::objects::TemplateObjectError::Corrupt)?,
        blob_key: row.try_get("blob_key").map_err(corrupt)?,
        bundle_sha256: row.try_get("bundle_sha256").map_err(corrupt)?,
        bundle_bytes: u64::try_from(size)
            .map_err(|_| crate::objects::TemplateObjectError::Corrupt)?,
        seed_sha256: row.try_get("seed_sha256").map_err(corrupt)?,
    };
    let decoded = TemplateRow {
        id: row
            .try_get("id")
            .map_err(|error| unreadable(format!("environment template id: {error}")))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| unreadable(format!("environment template created_at: {error}")))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|error| unreadable(format!("environment template updated_at: {error}")))?,
        definition,
        artifact,
        network_explicit: row.try_get("network_explicit").map_err(|error| {
            unreadable(format!("environment template network_explicit: {error}"))
        })?,
    };
    decoded
        .validate()
        .map_err(|_| crate::objects::TemplateObjectError::Corrupt)?;
    Ok(decoded)
}

#[async_trait::async_trait]
impl TemplateStore for SwarmStateStore {
    async fn create_template(&self, row: TemplateRow) -> Result<(), StoreError> {
        row.validate()
            .map_err(|reason| StoreError::Unavailable(format!("invalid template: {reason}")))?;
        let definition = &row.definition;
        let desktop = definition
            .desktop
            .as_ref()
            .map(|desktop| json_value(desktop, "desktop"))
            .transpose()?
            .map(Json);
        let bundle_bytes = i64::try_from(row.artifact.bundle_bytes)
            .map_err(|_| StoreError::Unavailable("template bundle size is too large".into()))?;
        let affected = within_budget_mapped(
            "create_template",
            sqlx::query(INSERT_TEMPLATE_SQL)
                .bind(&row.id)
                .bind(row.created_at)
                .bind(row.updated_at)
                .bind(definition.name.as_deref())
                .bind(Json(json_value(
                    &definition.capability_directories,
                    "capability_directories",
                )?))
                .bind(desktop)
                .bind(Json(json_value(&definition.network, "network")?))
                .bind(Json(json_value(&definition.packages, "packages")?))
                .bind(Json(json_value(&definition.skills, "skills")?))
                .bind(Json(json_value(&row.artifact.manifest, "file_manifest")?))
                .bind(&row.artifact.blob_key)
                .bind(&row.artifact.bundle_sha256)
                .bind(bundle_bytes)
                .bind(&row.artifact.seed_sha256)
                .bind(row.network_explicit)
                .execute(self.pool()),
            |error| Some(db_error(error)),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(()),
            other => Err(unexplained("create_template", other)),
        }
    }

    async fn get_template(&self, id: &str) -> Result<Option<TemplateRow>, StoreError> {
        let rows = within_budget_mapped(
            "get_template",
            sqlx::query(SELECT_TEMPLATE_SQL)
                .bind(id.to_owned())
                .fetch_all(self.pool()),
            |error| Some(db_error(error)),
        )
        .await?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => decode_template(row).map(Some),
            rows => Err(StoreError::Unavailable(format!(
                "get_template: swarm state store returned {} rows where at most one was required",
                rows.len()
            ))),
        }
    }

    async fn list_templates(
        &self,
        window: &ResourceWindow,
    ) -> Result<Vec<TemplateRow>, StoreError> {
        let rows = within_budget_mapped(
            "list_templates",
            sqlx::query(LIST_TEMPLATES_SQL)
                .bind(window.after.clone().unwrap_or_default())
                .bind(window.order == crate::domain::ItemOrder::Asc)
                .bind(i64::from(window.fetch_limit()))
                .fetch_all(self.pool()),
            |error| Some(db_error(error)),
        )
        .await?;
        rows.iter().map(decode_template).collect()
    }

    async fn update_template_with_files(
        &self,
        id: &str,
        patch: TemplatePatch,
        replacement: Option<TemplateReplacement<'_>>,
    ) -> Result<(TemplateRow, Option<String>), StoreError> {
        const OP: &str = "update_template";
        let (transaction, row, retired) = within_batch(OP, 3, async {
            let mut transaction = self.begin(OP).await?;
            let current = sqlx::query(LOCK_TEMPLATE_SQL)
                .bind(id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| db_error(&error))?;
            let mut row = current
                .as_ref()
                .map(decode_template)
                .transpose()?
                .ok_or_else(|| StoreError::NotFound("environment template".into()))?;
            patch.apply_to(&mut row);
            let retired = if let Some(replacement) = replacement {
                replacement.apply_to(&mut row).await?
            } else {
                row.validate()
                    .map_err(|reason| StoreError::Unavailable(reason.into()))?;
                None
            };
            let definition = &row.definition;
            let desktop = definition.desktop.as_ref().map(Json);
            let artifact = &row.artifact;
            let updated = sqlx::query(UPDATE_TEMPLATE_SQL)
                .bind(id)
                .bind(row.updated_at)
                .bind(definition.name.as_deref())
                .bind(Json(&definition.capability_directories))
                .bind(desktop)
                .bind(Json(&definition.network))
                .bind(Json(&definition.packages))
                .bind(Json(&definition.skills))
                .bind(row.network_explicit)
                .bind(Json(&artifact.manifest))
                .bind(&artifact.blob_key)
                .bind(&artifact.bundle_sha256)
                .bind(artifact.bundle_bytes as i64)
                .bind(&artifact.seed_sha256)
                .execute(&mut *transaction)
                .await
                .map_err(|error| db_error(&error))?
                .rows_affected();
            if updated != 1 {
                return Err(unexplained(OP, updated));
            }
            Ok((transaction, row, retired))
        })
        .await?;
        if matches!(
            peri_time::timeout(REQUEST_BUDGET, transaction.commit()).await,
            Ok(Ok(()))
        ) {
            return Ok((row, retired));
        }
        // 对账不重放。若未读到本次更新，保留可能仍被提交/并发写入引用的新对象。
        if matches!(self.get_template(id).await, Ok(Some(current)) if current == row) {
            Ok((row, retired))
        } else {
            Err(StoreError::Unavailable(
                "template update outcome unconfirmed".into(),
            ))
        }
    }

    async fn delete_retired_template_object(
        &self,
        id: &str,
        key: &str,
        objects: &dyn TemplateObjectStore,
    ) -> Result<(), StoreError> {
        const OP: &str = "delete_retired_template_object";
        let (transaction, current) = within_batch(OP, 1, async {
            let mut transaction = self.begin(OP).await?;
            let current = sqlx::query_scalar::<_, String>(LOCK_BLOB_KEY_SQL)
                .bind(id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| db_error(&error))?;
            Ok((transaction, current))
        })
        .await?;
        if current.as_deref() != Some(key) {
            objects.delete(key).await?;
        }
        drop(transaction); // 无数据库写入，只释放行锁。
        Ok(())
    }

    async fn delete_template(&self, id: &str) -> Result<String, StoreError> {
        const OP: &str = "delete_template";
        let (transaction, key) = within_batch(OP, 1, async {
            let mut transaction = self.begin(OP).await?;
            let key = sqlx::query_scalar(DELETE_TEMPLATE_SQL)
                .bind(id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| db_error(&error))?
                .ok_or_else(|| StoreError::NotFound("environment template".into()))?;
            Ok((transaction, key))
        })
        .await?;
        if matches!(
            peri_time::timeout(REQUEST_BUDGET, transaction.commit()).await,
            Ok(Ok(()))
        ) {
            Ok(key)
        } else {
            Err(StoreError::Unavailable(
                "template deletion outcome unconfirmed".into(),
            ))
        }
    }
}
