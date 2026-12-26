//! Translate validated SDK options into one service command and an optional
//! stream configuration. Only workspace resolution may touch the filesystem.

use std::collections::BTreeMap;
use std::path::Path;

use axum::http::HeaderMap;
use serde_json::Value;

use super::metadata::metadata_invalid;
use super::{resolve_metadata, resolve_prompt_cache_options, CreateSessionBody};
use crate::domain::{resolve_cwd, PromptCacheOptions, SwarmError, UpdateField};
use crate::http::{agent_request, session_vaults};
use crate::service::CreateSessionCommand;

#[derive(Debug, Clone, Copy)]
pub(crate) struct StreamOptions {
    pub(crate) include_obfuscation: bool,
}

impl StreamOptions {
    pub(crate) fn new(include_obfuscation: Option<bool>) -> Self {
        Self {
            include_obfuscation: include_obfuscation.unwrap_or(true),
        }
    }
}

fn stream_options(body: &CreateSessionBody) -> Result<Option<StreamOptions>, SwarmError> {
    if !body.stream {
        if body.stream_options.is_keep() {
            return Ok(None);
        }
        return Err(metadata_invalid(
            "stream_options",
            "stream_options requires stream=true",
        ));
    }
    let include = match &body.stream_options {
        UpdateField::Keep => None,
        UpdateField::Set(Value::Object(map)) => {
            if let Some(field) = map.keys().find(|name| *name != "include_obfuscation") {
                return Err(agent_request::unknown_field(&format!(
                    "stream_options.{field}"
                )));
            }
            match map.get("include_obfuscation") {
                None => None,
                Some(Value::Bool(value)) => Some(*value),
                Some(_) => {
                    return Err(agent_request::io_error(
                        "stream_options.include_obfuscation",
                    ))
                }
            }
        }
        _ => return Err(agent_request::io_error("stream_options")),
    };
    Ok(Some(StreamOptions::new(include)))
}

/// Admission must fail before work starts if the caller expects billing or
/// access controls the local runtime cannot enforce.
pub(super) fn check_controls(
    review: &UpdateField<Value>,
    spend: &UpdateField<Value>,
    access: &UpdateField<Value>,
    expiration: &UpdateField<Value>,
) -> Result<(), SwarmError> {
    // An idle host timeout never deletes a session. Even null is an explicit
    // expiration policy and must not be acknowledged by this deployment.
    if !expiration.is_keep() {
        return Err(SwarmError::unsupported_contract_field(
            "expires_after",
            "expiration_unavailable",
        ));
    }
    match review {
        UpdateField::Keep => {}
        UpdateField::Set(Value::String(mode)) if mode == "none" => {}
        _ => return Err(super::unsupported_official_field("review")),
    }
    if !access.is_keep() {
        return Err(SwarmError::unsupported_contract_field(
            "access_programs",
            "access_programs_unavailable",
        ));
    }
    let UpdateField::Set(spend) = spend else {
        return Ok(());
    };
    let map = spend
        .as_object()
        .ok_or_else(|| agent_request::io_error("spend_control"))?;
    if let Some(field) = map.keys().find(|name| *name != "limit") {
        return Err(agent_request::unknown_field(&format!(
            "spend_control.{field}"
        )));
    }
    match map.get("limit") {
        Some(Value::Null) => Ok(()),
        Some(value) if value.as_u64().is_some_and(|cents| cents > 0) => {
            Err(SwarmError::unsupported_contract_field(
                "spend_control.limit",
                "spend_control_unavailable",
            ))
        }
        _ => Err(metadata_invalid(
            "spend_control.limit",
            "limit must be positive USD cents or null",
        )),
    }
}

pub(super) fn metadata(
    field: UpdateField<Value>,
) -> Result<UpdateField<BTreeMap<String, String>>, SwarmError> {
    Ok(match field {
        UpdateField::Keep => UpdateField::Keep,
        UpdateField::Clear => UpdateField::Clear,
        UpdateField::Set(value) => UpdateField::Set(resolve_metadata(&value, "metadata")?),
    })
}

pub(super) fn prompt_cache(
    field: UpdateField<Value>,
) -> Result<UpdateField<PromptCacheOptions>, SwarmError> {
    Ok(match field {
        UpdateField::Keep => UpdateField::Keep,
        UpdateField::Clear => UpdateField::Clear,
        UpdateField::Set(value) => match resolve_prompt_cache_options(&value)? {
            Some(options) => UpdateField::Set(options),
            None => UpdateField::Clear,
        },
    })
}

pub(crate) async fn resolve_create(
    mut body: CreateSessionBody,
    headers: &HeaderMap,
    root: &Path,
) -> Result<(CreateSessionCommand, Option<StreamOptions>), SwarmError> {
    let stream = stream_options(&body)?;
    check_controls(
        &body.review,
        &body.spend_control,
        &body.access_programs,
        &body.expires_after,
    )?;
    let vault_ids = session_vaults::resolve_ids(std::mem::take(&mut body.vault_ids))?;
    let vault_allowed_domains = session_vaults::resolve_network(&body)?;
    if (vault_allowed_domains.is_some()
        || matches!(&vault_ids, crate::vaults::session::VaultIds::Replace(ids) if !ids.is_empty()))
        && body
            .environment
            .as_ref()
            .and_then(|env| env.kind.as_deref())
            == Some("self_hosted")
    {
        return Err(crate::vaults::session::requires_hosted());
    }
    let logical_id = super::resolve_logical_id(&body, headers)?;
    let agent = super::resolve_create_agent(&body)?;
    let initial_input = super::resolve_create_input(&body)?;
    let (environment, environment_id) = super::resolve_environment(&body)?;
    let metadata = metadata(body.metadata)?;
    let prompt_cache_options = prompt_cache(body.prompt_cache_options)?;

    // Canonicalization may involve a remote filesystem. Keep it off the
    // async executor and run it only after all local checks have succeeded.
    let requested = body.cwd;
    let root = root.to_owned();
    let id = logical_id.clone();
    let cwd =
        tokio::task::spawn_blocking(move || resolve_cwd(requested.as_deref(), &root, &id, true))
            .await
            .map_err(|error| {
                tracing::error!(%error, "session workspace resolver stopped");
                SwarmError::upstream_unavailable("resolve_workspace")
            })??;
    Ok((
        CreateSessionCommand {
            logical_id,
            cwd,
            model: agent.model,
            instructions: agent.instructions,
            mcp_tools: agent.mcp_tools,
            saved_agent: agent.selection,
            metadata,
            prompt_cache_options,
            initial_input,
            initial_input_id: None,
            environment,
            environment_id,
            vault_ids,
            vault_allowed_domains,
            root_session_id: None,
            defer_initial_turn: stream.is_some(),
        },
        stream,
    ))
}
