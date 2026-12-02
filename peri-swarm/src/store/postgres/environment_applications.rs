//! 原子发布 seeded binding 和安全快照；schema v5 拥有删除级联。

use async_trait::async_trait;
use sqlx::types::Json;

use super::budget::{within_batch, within_budget_mapped, REQUEST_BUDGET};
use super::codec::bind_binding;
use super::sql::INSERT_BINDING_SQL;
use super::SwarmStateStore;
use crate::domain::template_bundle::TemplateManifestEntry;
use crate::store::{
    ApplicationWriteError, EnvironmentApplicationRow, EnvironmentApplicationStore, StoreError,
    SwarmBindingRow,
};

const INSERT_APPLICATION: &str = "INSERT INTO swarm_environment_applications
    (logical_env_id, environment_template_id, seed_sha256, files) VALUES ($1, $2, $3, $4)";
const SELECT_APPLICATION: &str = "SELECT environment_template_id, seed_sha256, files
    FROM swarm_environment_applications WHERE logical_env_id = $1";

fn storage_error() -> StoreError {
    StoreError::Unavailable("environment application database operation failed".into())
}

#[async_trait]
impl EnvironmentApplicationStore for SwarmStateStore {
    async fn create_application(
        &self,
        binding: &SwarmBindingRow,
        application: &EnvironmentApplicationRow,
    ) -> Result<(), ApplicationWriteError> {
        const OP: &str = "create_environment_application";
        application
            .validate_new_binding(binding)
            .map_err(|_| ApplicationWriteError::NotCommitted)?;
        let transaction = within_batch(OP, 3, async {
            let mut tx = self.begin(OP).await?;
            let binding_rows = bind_binding(sqlx::query(INSERT_BINDING_SQL), binding)
                .execute(&mut *tx)
                .await
                .map_err(|_| storage_error())?
                .rows_affected();
            let application_rows = sqlx::query(INSERT_APPLICATION)
                .bind(&application.logical_env_id)
                .bind(&application.environment_template_id)
                .bind(&application.seed_sha256)
                .bind(Json(&application.files))
                .execute(&mut *tx)
                .await
                .map_err(|_| storage_error())?
                .rows_affected();
            if (binding_rows, application_rows) != (1, 1) {
                return Err(storage_error());
            }
            Ok(tx)
        })
        .await
        .map_err(|_| ApplicationWriteError::NotCommitted)?;
        match peri_time::timeout(REQUEST_BUDGET, transaction.commit()).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(sqlx::Error::Database(error)))
                if error.code().is_some_and(|code| {
                    code.starts_with("23") || matches!(code.as_ref(), "40001" | "40P01")
                }) =>
            {
                Err(ApplicationWriteError::NotCommitted)
            }
            _ => Err(ApplicationWriteError::Unconfirmed),
        }
    }

    async fn get_application(
        &self,
        logical_env_id: &str,
    ) -> Result<Option<EnvironmentApplicationRow>, StoreError> {
        let row = within_budget_mapped(
            "get_environment_application",
            sqlx::query_as::<_, (String, String, Json<Vec<TemplateManifestEntry>>)>(
                SELECT_APPLICATION,
            )
            .bind(logical_env_id)
            .fetch_optional(self.pool()),
            |_| Some(storage_error()),
        )
        .await?;
        row.map(|(environment_template_id, seed_sha256, Json(files))| {
            let row = EnvironmentApplicationRow {
                logical_env_id: logical_env_id.to_owned(),
                environment_template_id,
                seed_sha256,
                files,
            };
            row.validate()?;
            Ok(row)
        })
        .transpose()
    }
}

#[cfg(test)]
#[path = "environment_applications_test.rs"]
mod tests;
