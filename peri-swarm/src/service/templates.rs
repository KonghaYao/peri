//! 模板 CRUD：对象先于数据库写入；公开读取只投影状态库清单。

use crate::domain::official::unix_now;
use crate::domain::template_bundle::{bundle_sha256, TemplateBundle};
use crate::domain::{
    issue_id, EnvironmentTemplateDeleted, ErrorCode, ErrorKind, OfficialEnvironmentTemplate,
    ResourcePage, ResourceWindow, SwarmError, TemplateArtifact, TemplateDefinition, TemplatePatch,
    TemplateRow, ENVIRONMENT_TEMPLATE_ID_PREFIX,
};
use crate::objects::{TemplateObjectError, TemplateObjectStore};
use crate::store::{StoreError, TemplateReplacement, TemplateStore};

pub(crate) fn storage_failure(
    id: &str,
    stage: &'static str,
    error: TemplateObjectError,
) -> SwarmError {
    let reason = match error {
        TemplateObjectError::NotFound => "not_found",
        TemplateObjectError::TooLarge => "too_large",
        TemplateObjectError::Corrupt | TemplateObjectError::InvalidKey => "corrupt",
        TemplateObjectError::Unavailable | TemplateObjectError::Permission => "io",
    };
    tracing::warn!(
        template_id = id,
        stage,
        reason,
        "template storage unavailable"
    );
    SwarmError::new(
        ErrorKind::Unavailable,
        ErrorCode::TemplateStorageUnavailable,
        "environment template storage is unavailable",
    )
}

fn unavailable(id: Option<&str>, stage: &'static str) -> SwarmError {
    tracing::warn!(
        template_id = id,
        stage,
        reason = "state_unavailable",
        "template operation failed"
    );
    SwarmError::registry_unavailable(stage)
}

// CRUD 接受安全的资源 ID 形状，未知 ID 由注册表裁决；新 ID 总是 UUIDv7。
pub(crate) fn check_id(id: &str, field: &'static str) -> Result<(), SwarmError> {
    if id.len() <= 64
        && id
            .strip_prefix(ENVIRONMENT_TEMPLATE_ID_PREFIX)
            .is_some_and(|suffix| {
                !suffix.is_empty()
                    && suffix.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                    })
            })
    {
        return Ok(());
    }
    Err(SwarmError::invalid_input("invalid environment template id")
        .with_details(serde_json::json!({"field": field})))
}

fn prepare(
    id: &str,
    objects: Option<&dyn TemplateObjectStore>,
    files: &TemplateBundle,
) -> Result<(TemplateArtifact, Vec<u8>), SwarmError> {
    if files.files().is_empty() {
        return Ok((TemplateArtifact::empty(), Vec::new()));
    }
    let objects =
        objects.ok_or_else(|| storage_failure(id, "prepare", TemplateObjectError::Unavailable))?;
    let bytes = files.encode();
    let digest = bundle_sha256(&bytes);
    let artifact = TemplateArtifact {
        manifest: files.manifest(),
        blob_key: format!("{}/{id}/{digest}.bundle", objects.key_prefix()),
        bundle_sha256: digest,
        bundle_bytes: bytes.len() as u64,
        seed_sha256: files.seed_sha256(),
    };
    Ok((artifact, bytes))
}

pub async fn create_template(
    store: &dyn TemplateStore,
    objects: Option<&dyn TemplateObjectStore>,
    definition: TemplateDefinition,
    files: Option<&TemplateBundle>,
) -> Result<OfficialEnvironmentTemplate, SwarmError> {
    let now = unix_now();
    let mut row = TemplateRow::new(
        issue_id(ENVIRONMENT_TEMPLATE_ID_PREFIX),
        now,
        now,
        definition,
    );
    if let Some(files) = files {
        let (artifact, bytes) = prepare(&row.id, objects, files)?;
        if let Some(objects) = objects.filter(|_| !bytes.is_empty()) {
            objects
                .put_if_absent(&artifact.blob_key, &bytes)
                .await
                .map_err(|error| storage_failure(&row.id, "create_object", error))?;
        }
        row.artifact = artifact;
    }
    match store.create_template(row.clone()).await {
        Ok(()) => Ok(row.object()),
        Err(StoreError::Conflict(_)) => Err(SwarmError::new(
            ErrorKind::Conflict,
            ErrorCode::IdentityConflict,
            "environment template identity conflict",
        )),
        // 若提交回执丢失，只读对账。未确认的对象保留给受控 orphan 清理。
        Err(_) if matches!(store.get_template(&row.id).await, Ok(Some(current)) if current == row) => {
            Ok(row.object())
        }
        Err(_) => Err(unavailable(Some(&row.id), "create_template")),
    }
}

pub async fn get_template(
    store: &dyn TemplateStore,
    id: &str,
) -> Result<OfficialEnvironmentTemplate, SwarmError> {
    check_id(id, "environment_template_id")?;
    match store.get_template(id).await {
        Ok(Some(row)) => Ok(row.object()),
        Ok(None) => Err(SwarmError::unknown_environment_template(id)),
        Err(_) => Err(unavailable(Some(id), "get_template")),
    }
}

pub type TemplatesPage = ResourcePage<OfficialEnvironmentTemplate>;

pub async fn list_templates(
    store: &dyn TemplateStore,
    window: &ResourceWindow,
) -> Result<TemplatesPage, SwarmError> {
    let rows = store
        .list_templates(window)
        .await
        .map_err(|_| unavailable(None, "list_templates"))?;
    let data = rows.into_iter().map(|row| row.object()).collect();
    let limit = usize::try_from(window.limit).unwrap_or(usize::MAX);
    Ok(TemplatesPage::from_rows(data, limit, |template| {
        &template.id
    }))
}

pub async fn update_template(
    store: &dyn TemplateStore,
    objects: Option<&dyn TemplateObjectStore>,
    id: &str,
    mut patch: TemplatePatch,
    files: Option<&TemplateBundle>,
) -> Result<OfficialEnvironmentTemplate, SwarmError> {
    check_id(id, "environment_template_id")?;
    patch.updated_at = unix_now();
    let prepared = files.map(|files| prepare(id, objects, files)).transpose()?;
    let (artifact, bytes);
    let replacement = if let Some(prepared) = prepared {
        (artifact, bytes) = prepared;
        Some(TemplateReplacement {
            artifact,
            object: objects
                .filter(|_| !bytes.is_empty())
                .map(|store| (store, bytes.as_slice())),
        })
    } else {
        None
    };
    match store
        .update_template_with_files(id, patch, replacement)
        .await
    {
        Ok((row, retired)) => {
            if let Some(key) = retired {
                match objects {
                    Some(objects)
                        if store
                            .delete_retired_template_object(id, &key, objects)
                            .await
                            .is_ok() => {}
                    _ => warn_cleanup(id, "retire_object"),
                }
            }
            Ok(row.object())
        }
        Err(StoreError::NotFound(_)) => Err(SwarmError::unknown_environment_template(id)),
        Err(StoreError::TemplateObject(error)) => Err(storage_failure(id, "update_object", error)),
        Err(_) => Err(unavailable(Some(id), "update_template")),
    }
}

pub async fn delete_template(
    store: &dyn TemplateStore,
    objects: Option<&dyn TemplateObjectStore>,
    id: &str,
) -> Result<EnvironmentTemplateDeleted, SwarmError> {
    check_id(id, "environment_template_id")?;
    match store.delete_template(id).await {
        Ok(key) => {
            if !key.is_empty() {
                match objects {
                    Some(objects)
                        if key.rsplit('/').nth(1) == Some(id)
                            && objects.delete(&key).await.is_ok() => {}
                    _ => warn_cleanup(id, "delete_object"),
                }
            }
            Ok(EnvironmentTemplateDeleted::new(id))
        }
        Err(StoreError::NotFound(_)) => Err(SwarmError::unknown_environment_template(id)),
        Err(StoreError::InUse { .. }) => Err(SwarmError::new(
            ErrorKind::Conflict,
            ErrorCode::EnvironmentTemplateInUse,
            "environment template is referenced by an automation",
        )),
        Err(_) => Err(unavailable(Some(id), "delete_template")),
    }
}

#[cfg(test)]
#[path = "templates_test.rs"]
mod tests;

fn warn_cleanup(id: &str, stage: &'static str) {
    tracing::warn!(
        template_id = id,
        stage,
        reason = "cleanup_failed",
        "template object retained"
    );
}
