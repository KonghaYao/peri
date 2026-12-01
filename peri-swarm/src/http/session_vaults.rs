//! 顶层 Vault 挂载意图与会话专用网络请求。

use serde_json::Value;

use super::request::CreateSessionBody;
use crate::domain::SwarmError;
use crate::service::UpdateField;
use crate::vaults::session::{network_unsupported, session_error, VaultIds};
use crate::vaults::{validation, VaultError};

pub(super) fn has_create_intent(body: &CreateSessionBody) -> bool {
    !body.vault_ids.is_keep()
        || body
            .environment
            .as_ref()
            .is_some_and(|env| !env.network.is_keep())
}

pub(super) fn resolve_ids(field: UpdateField<Value>) -> Result<VaultIds, SwarmError> {
    let value = match field {
        UpdateField::Keep => return Ok(VaultIds::Keep),
        UpdateField::Clear => return Ok(VaultIds::Replace(Vec::new())),
        UpdateField::Set(value) => value,
    };
    let ids = serde_json::from_value(value)
        .map_err(|_| session_error(VaultError::Invalid("vault_ids")))?;
    validation::mount_vault_ids(ids)
        .map(VaultIds::Replace)
        .map_err(session_error)
}

pub(super) fn resolve_network(body: &CreateSessionBody) -> Result<Option<Vec<String>>, SwarmError> {
    let Some(env) = body.environment.as_ref() else {
        return Ok(None);
    };
    let network = match &env.network {
        UpdateField::Keep => return Ok(None),
        UpdateField::Clear => return Err(network_unsupported()),
        UpdateField::Set(network) => network,
    };
    let object = network.as_object().ok_or_else(network_unsupported)?;
    if object.len() != 2 || object.get("access").and_then(Value::as_str) != Some("restricted") {
        return Err(network_unsupported());
    }
    let domains = object
        .get("allowed_domains")
        .cloned()
        .ok_or_else(network_unsupported)?;
    let domains = serde_json::from_value(domains).map_err(|_| network_unsupported())?;
    validation::allowed_domains(domains)
        .map(Some)
        .map_err(|_| network_unsupported())
}
