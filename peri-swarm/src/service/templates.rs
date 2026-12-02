//! Environment-template registry operations
//! (`/v1/agents/environments/templates`).
//!
//! Templates are a declarative registry in this deployment: the only official
//! reference point (`environments.create` and an automation target's
//! `environment_template_id`) stays a `422`, so no sandbox applies a template.
//! Confidential or archive-carrying inputs never reach this module (the request
//! layer rejects them); the stored fields are exactly the safe metadata the
//! official response returns.

use crate::domain::official::unix_now;
use crate::domain::{
    issue_id, EnvironmentTemplateDeleted, OfficialEnvironmentTemplate, ResourcePage,
    ResourceWindow, SwarmError, TemplateDefinition, TemplatePatch, TemplateRow,
    ENVIRONMENT_TEMPLATE_ID_PREFIX,
};
use crate::store::{StoreError, TemplateStore};

fn unavailable(operation: &'static str, error: StoreError) -> SwarmError {
    tracing::warn!(operation, error = %error, "environment template operation failed");
    SwarmError::registry_unavailable(operation)
}

/// `POST /v1/agents/environments/templates`.
pub async fn create_template(
    store: &dyn TemplateStore,
    definition: TemplateDefinition,
) -> Result<OfficialEnvironmentTemplate, SwarmError> {
    let now = unix_now();
    let row = TemplateRow {
        id: issue_id(ENVIRONMENT_TEMPLATE_ID_PREFIX),
        created_at: now,
        updated_at: now,
        definition,
    };
    store.create_template(row.clone()).await.map_err(|error| {
        tracing::warn!(operation = "create_template", error = %error, "environment template operation failed");
        match error {
            StoreError::Conflict(_) => SwarmError::new(
                crate::domain::ErrorKind::Conflict,
                crate::domain::ErrorCode::IdentityConflict,
                "environment template identity conflict",
            ),
            other => unavailable("create_template", other),
        }
    })?;
    Ok(row.object())
}

/// `GET /v1/agents/environments/templates/{environment_template_id}`.
pub async fn get_template(
    store: &dyn TemplateStore,
    id: &str,
) -> Result<OfficialEnvironmentTemplate, SwarmError> {
    match store.get_template(id).await {
        Ok(Some(row)) => Ok(row.object()),
        Ok(None) => Err(SwarmError::unknown_environment_template(id)),
        Err(error) => Err(unavailable("get_template", error)),
    }
}

/// `GET /v1/agents/environments/templates`.
pub type TemplatesPage = ResourcePage<OfficialEnvironmentTemplate>;

pub async fn list_templates(
    store: &dyn TemplateStore,
    window: &ResourceWindow,
) -> Result<TemplatesPage, SwarmError> {
    let rows = store
        .list_templates(window)
        .await
        .map_err(|error| unavailable("list_templates", error))?;
    let data = rows.into_iter().map(|row| row.object()).collect();
    let limit = usize::try_from(window.limit).unwrap_or(usize::MAX);
    Ok(TemplatesPage::from_rows(data, limit, |template| {
        &template.id
    }))
}

/// `POST /v1/agents/environments/templates/{environment_template_id}`.
pub async fn update_template(
    store: &dyn TemplateStore,
    id: &str,
    mut patch: TemplatePatch,
) -> Result<OfficialEnvironmentTemplate, SwarmError> {
    patch.updated_at = unix_now();
    match store.update_template(id, patch).await {
        Ok(row) => Ok(row.object()),
        Err(StoreError::NotFound(_)) => Err(SwarmError::unknown_environment_template(id)),
        Err(error) => Err(unavailable("update_template", error)),
    }
}

/// `DELETE /v1/agents/environments/templates/{environment_template_id}`.
pub async fn delete_template(
    store: &dyn TemplateStore,
    id: &str,
) -> Result<EnvironmentTemplateDeleted, SwarmError> {
    match store.delete_template(id).await {
        Ok(()) => Ok(EnvironmentTemplateDeleted::new(id)),
        Err(StoreError::NotFound(_)) => Err(SwarmError::unknown_environment_template(id)),
        Err(error) => Err(unavailable("delete_template", error)),
    }
}
