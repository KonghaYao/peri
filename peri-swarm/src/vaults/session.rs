//! 会话装配的非密意图与资格；不从 live Vault 推断持久挂载。

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::domain::{
    EnvironmentKind, ErrorCode, ErrorKind, InputKind, InputMode, InputSubmission, SwarmError,
};

use super::{validation, VaultError};

pub(crate) const ENV_PREFIX: &str = "env_vlt_";

/// Rivet 只传省略或替换意图；HTTP 的 `null` 与 `[]` 均为替换成空集合。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultIds {
    #[default]
    Keep,
    Replace(Vec<String>),
}

impl VaultIds {
    pub fn is_keep(&self) -> bool {
        matches!(self, Self::Keep)
    }

    pub(crate) fn normalized(&self) -> Result<Option<Vec<String>>, SwarmError> {
        match self {
            Self::Keep => Ok(None),
            Self::Replace(ids) => validation::mount_vault_ids(ids.clone())
                .map(Some)
                .map_err(session_error),
        }
    }
}

/// 初始输入的收据键由调用方给出：vault 内部键带 `initial:` 前缀，不会与
/// 客户端（`POST /events` 只接受 UUID）的输入键相撞。
pub(crate) fn initial_submission(input_id: &str, text: &str) -> InputSubmission {
    InputSubmission {
        input_id: input_id.to_owned(),
        kind: InputKind::User,
        mode: InputMode::Turn,
        text: Some(text.to_owned()),
        attachments: Vec::new(),
        plugin_selections: Vec::new(),
        original_draft: None,
    }
}

pub(crate) fn dedicated(id: &str) -> bool {
    id.starts_with(ENV_PREFIX)
}

/// 沙箱命名空间内 workspace 路径的绝对性。
///
/// `MountIdentity.workspace_path` 由 Vault 桥返回，是沙箱内的命名空间路径
/// （`<sandbox root>/<sandbox_id>/workspace`），不是宿主文件路径；唯一真实桥
/// （Linux 私有 UDS）只产生 POSIX 路径。宿主 `Path::is_absolute()` 在 Windows
/// 要求 prefix + root，会把 `/workspace/env_vlt_x` 判成相对路径，因此这里按
/// 沙箱语义判定：以 POSIX 根开头即绝对。
///
/// 在 Unix 上该谓词与原 `Path::is_absolute()` 等价；宿主原生绝对路径
/// （如 `C:\...`）不属于沙箱命名空间，仍按非法拒绝。
pub(crate) fn is_absolute_workspace(value: &str) -> bool {
    value.starts_with('/')
}

pub(crate) fn wants_dedicated(
    enabled: bool,
    kind: EnvironmentKind,
    environment_id: Option<&str>,
    has_tools: bool,
    ids: Option<&[String]>,
    allowed_domains: Option<&[String]>,
) -> Result<bool, SwarmError> {
    let requires = ids.is_some_and(|ids| !ids.is_empty()) || allowed_domains.is_some();
    if requires && !enabled {
        return Err(session_error(VaultError::Disabled));
    }
    if requires && (kind != EnvironmentKind::OpenAiHosted || environment_id.is_some()) {
        return Err(requires_hosted());
    }
    if environment_id.is_some_and(dedicated) {
        return Err(requires_hosted());
    }
    let dedicated = enabled
        && kind == EnvironmentKind::OpenAiHosted
        && environment_id.is_none()
        && (ids.is_some() || allowed_domains.is_some());
    if dedicated && has_tools {
        return Err(requires_hosted());
    }
    Ok(dedicated)
}

pub(crate) fn requires_hosted() -> SwarmError {
    error(
        ErrorKind::Unprocessable,
        ErrorCode::VaultRequiresHostedEnvironment,
        "Vaults require a dedicated openai_hosted environment without application tools",
        Some("environment"),
    )
}

pub(crate) fn network_unsupported() -> SwarmError {
    error(
        ErrorKind::Unprocessable,
        ErrorCode::VaultNetworkUnsupported,
        "the Vault network must use restricted access with an explicit domain list",
        Some("environment.network"),
    )
}

pub(crate) fn error(
    kind: ErrorKind,
    code: ErrorCode,
    message: &'static str,
    param: Option<&'static str>,
) -> SwarmError {
    SwarmError::new(kind, code, message).with_details(json!({ "param": param, "field": param }))
}

pub(crate) fn session_error(error: VaultError) -> SwarmError {
    let (kind, code, param) = match error {
        VaultError::Invalid(field) => (ErrorKind::BadRequest, ErrorCode::InvalidInput, Some(field)),
        VaultError::UnknownVault => (
            ErrorKind::NotFound,
            ErrorCode::UnknownVault,
            Some("vault_ids"),
        ),
        VaultError::Conflict => (
            ErrorKind::Conflict,
            ErrorCode::IdentityConflict,
            Some("vault_ids"),
        ),
        VaultError::Quota => (
            ErrorKind::Conflict,
            ErrorCode::VaultQuotaExceeded,
            Some("vault_ids"),
        ),
        VaultError::Disabled => (ErrorKind::Unavailable, ErrorCode::VaultsDisabled, None),
        VaultError::KeyUnavailable => {
            (ErrorKind::Unavailable, ErrorCode::VaultKeyUnavailable, None)
        }
        VaultError::CredentialUnavailable => (
            ErrorKind::Unavailable,
            ErrorCode::VaultCredentialUnavailable,
            None,
        ),
        VaultError::SnapshotUnavailable
        | VaultError::PreflightChanged
        | VaultError::UnknownCredential
        | VaultError::UnknownSession => (
            ErrorKind::Unavailable,
            ErrorCode::VaultSnapshotUnavailable,
            None,
        ),
        VaultError::Unavailable | VaultError::CommitUnknown => (
            ErrorKind::Unavailable,
            ErrorCode::VaultStorageUnavailable,
            None,
        ),
    };
    SwarmError::new(kind, code, error.to_string())
        .with_details(json!({ "param": param, "field": param }))
}

#[cfg(test)]
#[path = "session_test.rs"]
mod tests;
