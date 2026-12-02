//! PostgreSQL half of [`TemplateStore`].
//!
//! Every nested object is JSONB and every list is a JSONB array, matching the
//! checks in `swarm_environment_templates`. `desktop` is the only nullable
//! object; the official `files`/`plugins` projections are not stored (this
//! deployment rejects them before a row is built).

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::types::Json;
use sqlx::Row;

use super::budget::{unexplained, unreadable, within_batch, within_budget};
use super::{commit, SwarmStateStore};
use crate::domain::{
    ResourceWindow, TemplateDefinition, TemplateDesktop, TemplateNetwork, TemplatePackages,
    TemplatePatch, TemplateRow, TemplateSkill,
};
use crate::store::{StoreError, TemplateStore};

const INSERT_TEMPLATE_SQL: &str =
    "INSERT INTO swarm_environment_templates (id, created_at, updated_at, name,
        capability_directories, desktop, network, packages, skills)
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)";
const SELECT_TEMPLATE_SQL: &str = "SELECT id, created_at, updated_at, name, capability_directories,
        desktop, network, packages, skills
     FROM swarm_environment_templates WHERE id = $1";
const LOCK_TEMPLATE_SQL: &str = "SELECT id, created_at, updated_at, name, capability_directories,
        desktop, network, packages, skills
     FROM swarm_environment_templates WHERE id = $1 FOR UPDATE";
const UPDATE_TEMPLATE_SQL: &str = "UPDATE swarm_environment_templates SET updated_at = $2,
        name = $3, capability_directories = $4, desktop = $5, network = $6, packages = $7,
        skills = $8
     WHERE id = $1";
const DELETE_TEMPLATE_SQL: &str = "DELETE FROM swarm_environment_templates WHERE id = $1";
const LIST_TEMPLATES_SQL: &str = "SELECT id, created_at, updated_at, name, capability_directories,
        desktop, network, packages, skills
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
    Ok(TemplateRow {
        id: row
            .try_get("id")
            .map_err(|error| unreadable(format!("environment template id: {error}")))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| unreadable(format!("environment template created_at: {error}")))?,
        updated_at: row
            .try_get("updated_at")
            .map_err(|error| unreadable(format!("environment template updated_at: {error}")))?,
        definition: TemplateDefinition {
            name: row
                .try_get("name")
                .map_err(|error| unreadable(format!("environment template name: {error}")))?,
            capability_directories: decode_json(row, "capability_directories")?,
            desktop: decode_optional_json::<TemplateDesktop>(row, "desktop")?,
            network: decode_json::<TemplateNetwork>(row, "network")?,
            packages: decode_json::<TemplatePackages>(row, "packages")?,
            skills: decode_json::<Vec<TemplateSkill>>(row, "skills")?,
        },
    })
}

#[async_trait::async_trait]
impl TemplateStore for SwarmStateStore {
    async fn create_template(&self, row: TemplateRow) -> Result<(), StoreError> {
        let definition = &row.definition;
        let desktop = definition
            .desktop
            .as_ref()
            .map(|desktop| json_value(desktop, "desktop"))
            .transpose()?
            .map(Json);
        let affected = within_budget(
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
                .execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(()),
            other => Err(unexplained("create_template", other)),
        }
    }

    async fn get_template(&self, id: &str) -> Result<Option<TemplateRow>, StoreError> {
        let rows = within_budget(
            "get_template",
            sqlx::query(SELECT_TEMPLATE_SQL)
                .bind(id.to_owned())
                .fetch_all(self.pool()),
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
        let rows = within_budget(
            "list_templates",
            sqlx::query(LIST_TEMPLATES_SQL)
                .bind(window.after.clone().unwrap_or_default())
                .bind(window.order == crate::domain::ItemOrder::Asc)
                .bind(i64::from(window.fetch_limit()))
                .fetch_all(self.pool()),
        )
        .await?;
        rows.iter().map(decode_template).collect()
    }

    async fn update_template(
        &self,
        id: &str,
        patch: TemplatePatch,
    ) -> Result<TemplateRow, StoreError> {
        within_batch("update_template", 3, async {
            let mut transaction = self.begin("update_template").await?;
            let current = sqlx::query(LOCK_TEMPLATE_SQL)
                .bind(id.to_owned())
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("update_template", error))?;
            let mut row = current
                .as_ref()
                .map(decode_template)
                .transpose()?
                .ok_or_else(|| StoreError::NotFound(format!("environment template {id}")))?;
            patch.apply_to(&mut row.definition);
            row.updated_at = patch.updated_at;
            let definition = &row.definition;
            let desktop = definition
                .desktop
                .as_ref()
                .map(|desktop| json_value(desktop, "desktop"))
                .transpose()?
                .map(Json);
            let updated = sqlx::query(UPDATE_TEMPLATE_SQL)
                .bind(id.to_owned())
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
                .execute(&mut *transaction)
                .await
                .map_err(|error| super::budget::classify("update_template", error))?
                .rows_affected();
            if updated != 1 {
                return Err(unexplained("update_template", updated));
            }
            commit("update_template", transaction).await?;
            Ok(row)
        })
        .await
    }

    async fn delete_template(&self, id: &str) -> Result<(), StoreError> {
        let affected = within_budget(
            "delete_template",
            sqlx::query(DELETE_TEMPLATE_SQL)
                .bind(id.to_owned())
                .execute(self.pool()),
        )
        .await?
        .rows_affected();
        match affected {
            1 => Ok(()),
            0 => Err(StoreError::NotFound(format!("environment template {id}"))),
            other => Err(unexplained("delete_template", other)),
        }
    }
}
