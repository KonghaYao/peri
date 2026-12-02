//! D1：验证模板当前版本、预置冷态环境、原子发布其安全快照。

use crate::domain::template_bundle::{bundle_sha256, TemplateBundle, MAX_BUNDLE_BYTES};
use crate::domain::{
    issue_id, EnvironmentStatus, ErrorCode, ErrorKind, OfficialEnvironment, SwarmError,
    TemplateArtifact, TemplateNetwork, TemplateRow,
};
use crate::objects::{TemplateObjectError as ObjectError, TemplateObjectStore};
use crate::sandbox::{BunSandboxClient, SandboxClientError, SandboxMcpBinding, SeededReservation};
use crate::store::{
    ApplicationWriteError, EnvironmentApplicationRow, SwarmBindingRow, SwarmStore,
    TEMPLATE_ENVIRONMENT_PREFIX,
};

use super::templates::{check_id, storage_failure};

pub(super) struct ResolvedApplication {
    snapshot: EnvironmentApplicationRow,
    bundle: TemplateBundle,
}

fn unsupported_field(row: &TemplateRow) -> Option<&'static str> {
    let definition = &row.definition;
    if !definition.capability_directories.is_empty() {
        Some("capability_directories[0]")
    } else if definition.desktop.is_some() {
        Some("desktop")
    } else if row.network_explicit || definition.network != TemplateNetwork::default() {
        let defaults = TemplateNetwork::default();
        Some(if definition.network.access != defaults.access {
            "network.access"
        } else if !definition.network.allowed_domains.is_empty() {
            "network.allowed_domains[0]"
        } else if !definition.network.blocked_domains.is_empty() {
            "network.blocked_domains[0]"
        } else {
            "network"
        })
    } else if !definition.packages.npm.is_empty() {
        Some("packages.npm[0]")
    } else if !definition.packages.python.is_empty() {
        Some("packages.python[0]")
    } else if !definition.packages.system.is_empty() {
        Some("packages.system[0]")
    } else if !definition.skills.is_empty() {
        Some("skills[0]")
    } else {
        None
    }
}

pub(super) async fn resolve_template_application(
    store: &dyn SwarmStore,
    objects: Option<&dyn TemplateObjectStore>,
    template_id: &str,
) -> Result<ResolvedApplication, SwarmError> {
    check_id(template_id, "environment.environment_template_id")?;
    let fail = |error| storage_failure(template_id, "read_template", error);
    let templates = store
        .swarm_templates()
        .map_err(|_| fail(ObjectError::Unavailable))?;
    let mut reloaded = false;
    loop {
        let row = templates
            .get_template(template_id)
            .await
            .map_err(|error| match error {
                crate::store::StoreError::TemplateObject(error) => fail(error),
                _ => fail(ObjectError::Unavailable),
            })?
            .ok_or_else(|| SwarmError::unknown_environment_template(template_id))?;
        if let Some(field) = unsupported_field(&row) {
            return Err(SwarmError::unsupported_contract_field(
                &format!("environment_template.{field}"),
                "template_field_unavailable",
            ));
        }
        if row.id != template_id || row.validate().is_err() {
            return Err(fail(ObjectError::Corrupt));
        }
        let artifact = row.artifact;
        let bundle = match load_bundle(objects, template_id, &artifact).await {
            Ok(bundle) => bundle,
            // 更新提交后可以清掉旧对象。只重读一次，并用新行重新校验完整 bundle。
            Err(ObjectError::NotFound) if !reloaded => {
                reloaded = true;
                continue;
            }
            Err(error) => return Err(fail(error)),
        };
        return Ok(ResolvedApplication {
            bundle,
            snapshot: EnvironmentApplicationRow {
                logical_env_id: issue_id(TEMPLATE_ENVIRONMENT_PREFIX),
                environment_template_id: row.id,
                seed_sha256: artifact.seed_sha256,
                files: artifact.manifest,
            },
        });
    }
}

async fn load_bundle(
    objects: Option<&dyn TemplateObjectStore>,
    template_id: &str,
    artifact: &TemplateArtifact,
) -> Result<TemplateBundle, ObjectError> {
    let bundle = if artifact.manifest.is_empty() {
        TemplateBundle::new(Vec::new()).map_err(|_| ObjectError::Corrupt)?
    } else {
        let objects = objects.ok_or(ObjectError::Unavailable)?;
        let expected_key = format!(
            "{}/{template_id}/{}.bundle",
            objects.key_prefix(),
            artifact.bundle_sha256
        );
        if expected_key != artifact.blob_key {
            return Err(ObjectError::Corrupt);
        }
        let bytes = objects.get_bounded(&artifact.blob_key).await?;
        if bytes.len() > MAX_BUNDLE_BYTES {
            return Err(ObjectError::TooLarge);
        }
        if bytes.len() as u64 != artifact.bundle_bytes
            || bundle_sha256(&bytes) != artifact.bundle_sha256
        {
            return Err(ObjectError::Corrupt);
        }
        TemplateBundle::decode(&bytes).map_err(|_| ObjectError::Corrupt)?
    };
    if bundle.manifest() != artifact.manifest || bundle.seed_sha256() != artifact.seed_sha256 {
        return Err(ObjectError::Corrupt);
    }
    Ok(bundle)
}

pub(super) async fn publish(
    store: &dyn SwarmStore,
    client: &BunSandboxClient,
    template_id: &str,
    resolved: ResolvedApplication,
) -> Result<OfficialEnvironment, SwarmError> {
    let ResolvedApplication { snapshot, bundle } = resolved;
    let id = &snapshot.logical_env_id;
    let applications = store
        .swarm_environment_applications()
        .map_err(|_| state_failure("seed_application_port"))?;
    let seed = client
        .seeded_reservation(
            id,
            &snapshot.seed_sha256,
            SeededReservation::Create { files: &bundle },
        )
        .await
        .map_err(|error| seed_failure(id, "seed_create", error))?
        .ok_or_else(|| SwarmError::sandbox_bridge_unavailable("seed_create"))?;
    let binding = SwarmBindingRow {
        logical_env_id: id.clone(),
        logical_id: String::new(),
        sandbox_id: seed.sandbox_id,
        sandbox_root: seed
            .workspace_path
            .parent()
            .map_or_else(String::new, |path| path.to_string_lossy().into_owned()),
        workspace_path: seed.workspace_path.to_string_lossy().into_owned(),
        settings_profile: None,
        token_file: None,
        last_run_id: None,
        last_used_at: peri_time::now_utc_rfc3339(),
    };
    drop(bundle);
    match applications.create_application(&binding, &snapshot).await {
        Ok(()) => {}
        Err(ApplicationWriteError::NotCommitted) => {
            tracing::warn!(template_id, logical_env_id = %id, stage = "publish", reason = "not_committed", "seed application write failed");
            if matches!(store.swarm_get_binding(id).await, Ok(None)) {
                if let Err(error) = client
                    .seeded_reservation(
                        id,
                        &snapshot.seed_sha256,
                        SeededReservation::Abort {
                            sandbox_id: &binding.sandbox_id,
                        },
                    )
                    .await
                {
                    error.warn("seed_abort", Some(id));
                }
            }
            return Err(state_failure("seed_application_write"));
        }
        Err(ApplicationWriteError::Unconfirmed) => {
            // 提交不明时不 abort；只有同一快照、同一绑定可确认成功。
            let same = matches!(applications.get_application(id).await, Ok(Some(current)) if current == snapshot)
                && matches!(store.swarm_get_binding(id).await, Ok(Some(current)) if current == binding);
            if !same || !matches!(attach_seeded(store, client, &binding).await, Ok(Some(_))) {
                tracing::warn!(template_id, logical_env_id = %id, stage = "publish", reason = "commit_unconfirmed", "seed application retained for reconciliation");
                return Err(state_failure("seed_application_write"));
            }
        }
    }
    Ok(project(
        OfficialEnvironment::new(id, EnvironmentStatus::Pending, None),
        Some(snapshot),
    ))
}

pub(crate) async fn snapshot(
    store: &dyn SwarmStore,
    id: &str,
) -> Result<Option<EnvironmentApplicationRow>, SwarmError> {
    if !id.starts_with(TEMPLATE_ENVIRONMENT_PREFIX) {
        return Ok(None);
    }
    let failure = |_| state_failure("read_environment_application");
    let row = store
        .swarm_environment_applications()
        .map_err(failure)?
        .get_application(id)
        .await
        .map_err(failure)?
        .filter(|row| row.logical_env_id == id && row.validate().is_ok())
        .ok_or_else(|| state_failure("read_environment_application"))?;
    Ok(Some(row))
}

pub(crate) async fn attach_seeded(
    store: &dyn SwarmStore,
    client: &BunSandboxClient,
    binding: &SwarmBindingRow,
) -> Result<Option<SandboxMcpBinding>, SwarmError> {
    let id = &binding.logical_env_id;
    let Some(snapshot) = snapshot(store, id).await? else {
        return Ok(None);
    };
    client
        .seeded_reservation(
            id,
            &snapshot.seed_sha256,
            SeededReservation::Attach {
                sandbox_id: &binding.sandbox_id,
                workspace_path: &binding.workspace_path,
                file_count: snapshot.files.len(),
                total_bytes: snapshot.files.iter().map(|file| file.size_bytes).sum(),
            },
        )
        .await
        .map_err(|error| seed_failure(id, "seed_attach", error))?
        .map(Some)
        .ok_or_else(|| SwarmError::sandbox_bridge_unavailable("seed_attach"))
}

pub(super) fn project(
    mut environment: OfficialEnvironment,
    snapshot: Option<EnvironmentApplicationRow>,
) -> OfficialEnvironment {
    if let Some(snapshot) = snapshot {
        environment.files = snapshot.files.into_iter().map(|file| {
            let id = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, format!("{}:{}", environment.id, file.path).as_bytes());
            serde_json::json!({"type": "inline", "id": id, "path": file.path, "size_bytes": file.size_bytes})
        }).collect();
    }
    environment
}

#[cfg(test)]
#[path = "environment_application_test.rs"]
mod tests;

fn state_failure(operation: &'static str) -> SwarmError {
    SwarmError::upstream_unavailable(operation)
}

pub(super) fn seed_failure(id: &str, stage: &'static str, error: SandboxClientError) -> SwarmError {
    error.warn(stage, Some(id));
    if stage == "seed_create" && matches!(error, SandboxClientError::Rejected { status: 409, .. }) {
        return SwarmError::new(
            ErrorKind::Conflict,
            ErrorCode::FileConflict,
            "template files could not be placed in the workspace",
        );
    }
    SwarmError::sandbox_bridge_unavailable(stage)
}
