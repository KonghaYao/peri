//! Metadata and prompt-cache request parsing shared by create/update.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::domain::{
    ErrorCode, ErrorKind, PromptCacheOptions, PromptCacheTtl, SwarmError, MAX_METADATA_KEY_CHARS,
    MAX_METADATA_PAIRS, MAX_METADATA_VALUE_CHARS,
};

pub fn resolve_metadata(
    value: &Value,
    field: &str,
) -> Result<BTreeMap<String, String>, SwarmError> {
    let Value::Object(map) = value else {
        return Err(metadata_invalid(
            field,
            "metadata must be an object of string values",
        ));
    };
    if map.len() > MAX_METADATA_PAIRS {
        return Err(metadata_invalid(
            field,
            &format!("metadata must have at most {MAX_METADATA_PAIRS} pairs"),
        ));
    }
    let mut metadata = BTreeMap::new();
    for (key, value) in map {
        let path = format!("{field}.{key}");
        if key.contains('\0') {
            return Err(metadata_invalid(
                field,
                "metadata keys must not contain NUL",
            ));
        }
        if key.is_empty() || key.chars().count() > MAX_METADATA_KEY_CHARS {
            return Err(metadata_invalid(
                &path,
                &format!("metadata keys must be 1..={MAX_METADATA_KEY_CHARS} characters"),
            ));
        }
        let Some(text) = value.as_str() else {
            return Err(metadata_invalid(&path, "metadata values must be strings"));
        };
        if text.contains('\0') {
            return Err(metadata_invalid(
                &path,
                "metadata values must not contain NUL",
            ));
        }
        if text.chars().count() > MAX_METADATA_VALUE_CHARS {
            return Err(metadata_invalid(
                &path,
                &format!("metadata values must be at most {MAX_METADATA_VALUE_CHARS} characters"),
            ));
        }
        metadata.insert(key.clone(), text.to_owned());
    }
    Ok(metadata)
}

pub(super) fn metadata_invalid(field: &str, message: &str) -> SwarmError {
    SwarmError::invalid_input(message).with_details(json!({ "field": field }))
}

/// Official `Agent.model` is a string; an explicit `null` is a request error,
/// not "keep the current model".
pub(super) fn agent_model_not_string() -> SwarmError {
    SwarmError::new(
        ErrorKind::BadRequest,
        ErrorCode::InvalidRequest,
        "agent.model must be a string",
    )
    .with_details(json!({ "field": "agent.model" }))
}

/// Parse `prompt_cache_options`. `null` means "clear"; an object without `ttl`
/// uses the official `PromptCacheOptions.ttl` default of `30m`. Omission is
/// handled by the caller's [`UpdateField::Keep`].
pub fn resolve_prompt_cache_options(
    value: &Value,
) -> Result<Option<PromptCacheOptions>, SwarmError> {
    if value.is_null() {
        return Ok(None);
    }
    let Value::Object(map) = value else {
        return Err(metadata_invalid(
            "prompt_cache_options",
            "prompt_cache_options must be an object",
        ));
    };
    for key in map.keys() {
        if key != "ttl" {
            return Err(metadata_invalid(
                &format!("prompt_cache_options.{key}"),
                "only `ttl` is supported in prompt_cache_options",
            ));
        }
    }
    let ttl = match map.get("ttl") {
        // Official `PromptCacheOptions.ttl` defaults to 30 minutes.
        None => PromptCacheTtl::ThirtyMinutes,
        Some(ttl) => {
            let Some(ttl) = ttl.as_str() else {
                return Err(metadata_invalid(
                    "prompt_cache_options.ttl",
                    "ttl must be a string",
                ));
            };
            let Some(ttl) = PromptCacheTtl::parse(ttl) else {
                return Err(metadata_invalid(
                    "prompt_cache_options.ttl",
                    "ttl must be `30m` or `12h`",
                ));
            };
            ttl
        }
    };
    Ok(Some(PromptCacheOptions::new(ttl)))
}

/// Reject a value above the contract size limit, naming its field.
pub(super) fn check_len(field: &str, value: &str, max: usize) -> Result<(), SwarmError> {
    if value.contains('\0') {
        return Err(metadata_invalid(field, "field must not contain NUL"));
    }
    if value.len() > max {
        return Err(
            SwarmError::invalid_input("field exceeds the contract size limit").with_details(
                json!({
                    "field": field,
                    "maxBytes": max,
                    "actualBytes": value.len(),
                }),
            ),
        );
    }
    Ok(())
}
